//! Claude Code adapter (M1-05, `06-adapters.md` §4, `EVIDENCE.md` §4.1).
//!
//! Spawns `claude -p --output-format stream-json --verbose` directly with explicit flags,
//! strict allow-listed environment, retry watchdog with short cap, subagent cap, web search
//! toggle, and raw audit file capture. NEVER uses `--bare`, NEVER adds an API-key path, and
//! NEVER treats exit code 0 or `subtype: "success"` with `is_error: true` as `OK` (D30, D31).

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{
    DateTime, Datelike, FixedOffset, Local, LocalResult, NaiveTime, TimeZone, Utc, Weekday,
};
use serde_json::Value;

use crate::adapter::{
    allocate_resume_audit_files, classify_pure, exit_status_signal, is_process_group_alive,
    needs_quota_probe, run_command_with_timeout, spawn_in_process_group, stop_child_process_group,
    stop_process_group, Adapter, ClassifyContext, ClassifyInput, DEFAULT_PROBE_TIMEOUT_MS,
};
use crate::clock::{Clock, SystemClock};
use crate::env::{
    scan_env_for_api_keys, scan_process_env_for_api_keys, AllowListEnvBuilder, EnvConfig,
};
use crate::error::{AdapterError, Result};
use crate::types::{
    Clearance, EndClass, LegStartSpec, LimitWhat, NormalEvent, NormalEventKind, ParsedStream,
    PreflightOutcome, PreflightRefusalReason, QuotaProbeRow, SessionHandle, StopReason,
    TokenCounts, ToolPhase,
};

/// Default Claude retry watchdog cap (300,000 ms = 5 minutes, `06-adapters.md` §4).
pub const DEFAULT_WATCHDOG_MAX_WAIT_MS: u64 = 300_000;

/// Default max concurrent subagents per session (1 at start, `06-adapters.md` §4).
pub const DEFAULT_MAX_CONCURRENT_SUBAGENTS: u32 = 1;

/// Default polite stop grace period (10 seconds, `06-adapters.md` §2.6).
pub const DEFAULT_STOP_GRACE_MS: u64 = 10_000;

/// Default context token threshold for bare-429 context classification (150k tokens).
pub const DEFAULT_CONTEXT_LIMIT_TOKENS: u64 = 150_000;

/// How `ClaudeAdapter::probe_quota()` obtains quota readings without starting a model session.
#[derive(Debug, Clone)]
pub enum QuotaProbeMode {
    /// Parse Claude status-line JSON from a file on disk (`rate_limits.five_hour`, `seven_day`).
    StatusLineFile(PathBuf),
    /// Run the configured binary with non-conversation probe args (e.g. `hx-stub --quota-probe`).
    SubprocessArgs(Vec<String>),
    /// Ask for the tool's own `/usage`, which costs no tokens.
    Usage,
    /// Return static readings (for deterministic unit/integration tests).
    Static(Vec<QuotaProbeRow>),
    /// No external probe source configured; returns empty (quota comes only from stream events).
    None,
}

const USAGE: [&str; 5] = [
    "-p",
    "/usage",
    "--output-format",
    "stream-json",
    "--verbose",
];

/// Configuration for `ClaudeAdapter`.
#[derive(Clone)]
pub struct ClaudeAdapterConfig {
    /// Path to the pinned `claude` binary (or `hx-stub` in tests).
    pub binary_path: PathBuf,
    /// Pinned semantic version expected from `<binary> --version` (e.g. `"2.1.358"`).
    pub pinned_version: String,
    /// Optional expected lowercase SHA-256 hex digest of the binary (`06-adapters.md` §8).
    pub pinned_sha256: Option<String>,
    /// Version for which `hx doctor` passed (`None` -> `DoctorMissing`).
    pub doctor_passed_version: Option<String>,
    /// Owner attestation that paid overflow is switched off (D-02).
    pub overflow_attested_off: bool,
    /// Whether the worker sign-in check passed (D-03).
    pub signed_in: bool,
    /// Adapter quarantine flag (set on version drift or `DENIED`).
    pub quarantined: bool,
    /// Provider disabled flag (set on `AUTH` or by owner).
    pub disabled: bool,
    /// Highest confidentiality class cleared for Claude (`Open` or `Private`).
    pub clearance: Clearance,
    /// `CLAUDE_CODE_RETRY_WATCHDOG_MAX_USAGE_LIMIT_WAIT_MS` (default 300,000 ms).
    pub retry_watchdog_max_wait_ms: u64,
    /// `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS` (default 1).
    pub max_concurrent_subagents: u32,
    /// Disables web search tools (`--disallowedTools WebSearch,WebFetch`) for private legs.
    pub disable_web_search: bool,
    /// The agent does everything without a check by the tool (`bypassPermissions`).
    pub full_access: bool,
    /// Optional `--effort` value.
    pub effort: Option<String>,
    /// Base allow-listed environment configuration (`06-adapters.md` §2.8).
    pub env_config: EnvConfig,
    /// Optional parent-environment override for hermetic testing of API-key refusal (M1-T01k/T03a).
    /// When `None`, `std::env::vars()` is inspected.
    pub parent_env_override: Option<BTreeMap<String, String>>,
    /// Extra CLI arguments (e.g. `--scenario <path>` when driving `hx-stub`).
    /// Never permitted to contain `--bare`.
    pub extra_args: Vec<String>,
    /// Extra environment variables for the stub harness (still checked by API-key guard).
    pub extra_env: BTreeMap<String, String>,
    /// Grace window in milliseconds between SIGTERM and SIGKILL in `stop()`.
    pub stop_grace_ms: u64,
    /// Optional input-token limit separating `CONTEXT` from `THROTTLE` on bare 429s.
    pub context_limit_tokens: Option<u64>,
    /// Quota probe source.
    pub quota_probe_mode: QuotaProbeMode,
    /// Harness clock (never vendor-printed timestamps).
    pub clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for ClaudeAdapterConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeAdapterConfig")
            .field("binary_path", &self.binary_path)
            .field("pinned_version", &self.pinned_version)
            .field("pinned_sha256", &self.pinned_sha256)
            .field("doctor_passed_version", &self.doctor_passed_version)
            .field("overflow_attested_off", &self.overflow_attested_off)
            .field("signed_in", &self.signed_in)
            .field("quarantined", &self.quarantined)
            .field("disabled", &self.disabled)
            .field("clearance", &self.clearance)
            .field(
                "retry_watchdog_max_wait_ms",
                &self.retry_watchdog_max_wait_ms,
            )
            .field("max_concurrent_subagents", &self.max_concurrent_subagents)
            .field("disable_web_search", &self.disable_web_search)
            .field("full_access", &self.full_access)
            .field("effort", &self.effort)
            .field("stop_grace_ms", &self.stop_grace_ms)
            .field("context_limit_tokens", &self.context_limit_tokens)
            .finish()
    }
}

impl Default for ClaudeAdapterConfig {
    fn default() -> Self {
        Self {
            binary_path: PathBuf::from("claude"),
            pinned_version: "2.1.358".to_string(),
            pinned_sha256: None,
            doctor_passed_version: None,
            overflow_attested_off: false,
            signed_in: false,
            quarantined: false,
            disabled: false,
            clearance: Clearance::Open,
            retry_watchdog_max_wait_ms: DEFAULT_WATCHDOG_MAX_WAIT_MS,
            max_concurrent_subagents: DEFAULT_MAX_CONCURRENT_SUBAGENTS,
            disable_web_search: true,
            full_access: false,
            effort: None,
            env_config: EnvConfig::default(),
            parent_env_override: None,
            extra_args: Vec::new(),
            extra_env: BTreeMap::new(),
            stop_grace_ms: DEFAULT_STOP_GRACE_MS,
            context_limit_tokens: Some(DEFAULT_CONTEXT_LIMIT_TOKENS),
            quota_probe_mode: QuotaProbeMode::None,
            clock: Arc::new(SystemClock),
        }
    }
}

/// Claude Code adapter (`06-adapters.md` §4).
pub struct ClaudeAdapter {
    config: Mutex<ClaudeAdapterConfig>,
    children: Mutex<HashMap<u32, Child>>,
    session_counter: Mutex<u64>,
    probe_timeout: Mutex<Duration>,
}

fn permission_mode(cfg: &ClaudeAdapterConfig) -> &'static str {
    if cfg.full_access {
        "bypassPermissions"
    } else {
        "auto"
    }
}

impl ClaudeAdapter {
    pub fn new(config: ClaudeAdapterConfig) -> Self {
        Self {
            config: Mutex::new(config),
            children: Mutex::new(HashMap::new()),
            session_counter: Mutex::new(0),
            probe_timeout: Mutex::new(Duration::from_millis(DEFAULT_PROBE_TIMEOUT_MS)),
        }
    }

    /// Sets the bounded timeout used for `--version` and subprocess quota probes.
    pub fn set_probe_timeout(&self, timeout: Duration) {
        *self
            .probe_timeout
            .lock()
            .expect("probe_timeout mutex poisoned") = timeout;
    }

    fn probe_timeout(&self) -> Duration {
        *self
            .probe_timeout
            .lock()
            .expect("probe_timeout mutex poisoned")
    }

    /// Returns a snapshot of the current configuration.
    pub fn config_snapshot(&self) -> ClaudeAdapterConfig {
        self.config.lock().expect("config mutex poisoned").clone()
    }

    /// Updates quarantine state (e.g. when `DENIED` or `version_changed` occurs).
    pub fn set_quarantined(&self, quarantined: bool) {
        let mut cfg = self.config.lock().expect("config mutex poisoned");
        cfg.quarantined = quarantined;
    }

    /// Updates disabled state (e.g. when `AUTH` occurs).
    pub fn set_disabled(&self, disabled: bool) {
        let mut cfg = self.config.lock().expect("config mutex poisoned");
        cfg.disabled = disabled;
    }

    /// Builds the exact CLI argument vector for `claude -p ...` on `start()`.
    ///
    /// Guarantees `--output-format stream-json --verbose`, explicit permissions,
    /// deterministic session id, optional model and web-search disallow list, and
    /// NEVER `--bare` (D30).
    pub fn build_start_args(
        cfg: &ClaudeAdapterConfig,
        prompt: &str,
        model: &str,
        session_id: &str,
    ) -> Result<Vec<String>> {
        ensure_no_bare_flag(&cfg.extra_args)?;

        let mut args = Vec::new();
        args.extend(cfg.extra_args.iter().cloned());
        args.push("-p".to_string());
        args.push(prompt.to_string());
        args.push("--output-format".to_string());
        args.push("stream-json".to_string());
        args.push("--verbose".to_string());
        args.push("--permission-mode".to_string());
        args.push(permission_mode(cfg).to_string());
        args.push("--permission-prompts".to_string());
        args.push("none".to_string());
        args.push("--session-id".to_string());
        args.push(session_id.to_string());
        if !model.is_empty() {
            args.push("--model".to_string());
            args.push(model.to_string());
        }
        if let Some(effort) = &cfg.effort {
            args.push("--effort".to_string());
            args.push(effort.clone());
        }
        if cfg.disable_web_search {
            args.push("--disallowedTools".to_string());
            args.push("WebSearch,WebFetch".to_string());
        }

        ensure_no_bare_flag(&args)?;
        Ok(args)
    }

    /// Builds the exact CLI argument vector for `claude --resume <id> ...` inside one leg.
    pub fn build_resume_args(
        cfg: &ClaudeAdapterConfig,
        session_id: &str,
        msg: &str,
    ) -> Result<Vec<String>> {
        ensure_no_bare_flag(&cfg.extra_args)?;

        let mut args = Vec::new();
        args.extend(cfg.extra_args.iter().cloned());
        args.push("-p".to_string());
        args.push(msg.to_string());
        args.push("--resume".to_string());
        args.push(session_id.to_string());
        args.push("--output-format".to_string());
        args.push("stream-json".to_string());
        args.push("--verbose".to_string());
        args.push("--permission-mode".to_string());
        args.push(permission_mode(cfg).to_string());
        args.push("--permission-prompts".to_string());
        args.push("none".to_string());
        if cfg.disable_web_search {
            args.push("--disallowedTools".to_string());
            args.push("WebSearch,WebFetch".to_string());
        }

        ensure_no_bare_flag(&args)?;
        Ok(args)
    }

    /// Builds the strict allow-listed environment for a Claude leg (D30).
    pub fn build_leg_env(
        cfg: &ClaudeAdapterConfig,
        pack_env: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>> {
        let mut builder = AllowListEnvBuilder::from_config(&cfg.env_config);
        builder.extend(pack_env.iter().map(|(k, v)| (k.clone(), v.clone())));
        builder.extend(cfg.extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
        builder.insert("CLAUDE_CODE_RETRY_WATCHDOG", "1");
        builder.insert(
            "CLAUDE_CODE_RETRY_WATCHDOG_MAX_USAGE_LIMIT_WAIT_MS",
            cfg.retry_watchdog_max_wait_ms.to_string(),
        );
        builder.insert(
            "CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS",
            cfg.max_concurrent_subagents.to_string(),
        );
        builder.build("claude")
    }

    /// Waits for a spawned child process to exit (up to `timeout`) and updates `handle.exit_code`
    /// and `handle.signal`. Returns `Ok(true)` if the process exited, `Ok(false)` on timeout.
    pub fn wait_for_exit(&self, handle: &mut SessionHandle, timeout: Duration) -> Result<bool> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let mut guard = self.children.lock().expect("children mutex poisoned");
            if let Some(child) = guard.get_mut(&handle.pid) {
                if let Some(status) = child.try_wait()? {
                    handle.exit_code = status.code();
                    handle.signal = exit_status_signal(&status);
                    guard.remove(&handle.pid);
                    return Ok(true);
                }
            } else {
                // Not tracked in this process (e.g., adopted or already reaped).
                return Ok(!is_process_group_alive(handle.pgid));
            }
            drop(guard);

            if std::time::Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn next_session_uuid(&self, leg_id: &str) -> String {
        let mut ctr = self
            .session_counter
            .lock()
            .expect("session_counter mutex poisoned");
        *ctr += 1;
        let seq = *ctr;
        let digest = hx_core::sha256_hex(format!("hx-claude-session:{leg_id}:{seq}").as_bytes());
        // Format deterministic UUIDv4-shaped string from SHA-256 prefix.
        format!(
            "{}-{}-4{}-8{}-{}",
            &digest[0..8],
            &digest[8..12],
            &digest[13..16],
            &digest[17..20],
            &digest[20..32]
        )
    }

    fn query_binary_version(cfg: &ClaudeAdapterConfig, timeout: Duration) -> Result<String> {
        let mut builder = AllowListEnvBuilder::from_config(&cfg.env_config);
        builder.extend(cfg.extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
        builder.strip_api_keys();
        let env = builder.build("claude")?;

        let mut cmd = Command::new(&cfg.binary_path);
        cmd.args(&cfg.extra_args)
            .arg("--version")
            .env_clear()
            .envs(env);

        let grace = Duration::from_millis(cfg.stop_grace_ms.min(2_000));
        let output = run_command_with_timeout(&mut cmd, timeout, grace)
            .map_err(|e| AdapterError::SpawnFailed(format!("--version failed: {e}")))?;
        if !output.status.success() {
            let err_txt = String::from_utf8_lossy(&output.stderr);
            return Err(AdapterError::SpawnFailed(format!(
                "--version exited with {:?}: {}",
                output.status.code(),
                err_txt.trim()
            )));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(extract_version_token(&stdout))
    }
}

impl Adapter for ClaudeAdapter {
    fn tool_name(&self) -> &str {
        "claude"
    }

    fn preflight(&self) -> PreflightOutcome {
        let cfg = self.config_snapshot();
        let now = cfg.clock.now();

        if cfg.disabled {
            return PreflightOutcome::refused(
                "claude",
                PreflightRefusalReason::Disabled,
                Some("provider disabled".to_string()),
                now,
            );
        }

        if cfg.quarantined {
            return PreflightOutcome::refused(
                "claude",
                PreflightRefusalReason::Quarantined,
                Some("adapter quarantined until hx doctor passes".to_string()),
                now,
            );
        }

        if let Err(err) = ensure_no_bare_flag(&cfg.extra_args) {
            return PreflightOutcome::refused(
                "claude",
                PreflightRefusalReason::BareFlagForbidden,
                Some(err.to_string()),
                now,
            );
        }

        // 1. Binary exists at pinned path.
        if !cfg.binary_path.is_file() {
            return PreflightOutcome::refused(
                "claude",
                PreflightRefusalReason::BinaryMissing,
                Some(format!("binary not found at {}", cfg.binary_path.display())),
                now,
            );
        }

        // 2. Binary SHA-256 check (if pinned).
        if let Some(expected_sha) = &cfg.pinned_sha256 {
            match fs::read(&cfg.binary_path) {
                Ok(bytes) => {
                    let actual_sha = hx_core::sha256_hex(&bytes);
                    if !actual_sha.eq_ignore_ascii_case(expected_sha) {
                        self.set_quarantined(true);
                        return PreflightOutcome::refused(
                            "claude",
                            PreflightRefusalReason::VersionChanged,
                            Some(format!(
                                "binary sha256 mismatch: expected {expected_sha}, got {actual_sha}"
                            )),
                            now,
                        );
                    }
                }
                Err(e) => {
                    return PreflightOutcome::refused(
                        "claude",
                        PreflightRefusalReason::BinaryMissing,
                        Some(format!("failed reading binary: {e}")),
                        now,
                    );
                }
            }
        }

        // 3. `--version` equals pinned version.
        match Self::query_binary_version(&cfg, self.probe_timeout()) {
            Ok(actual_version) => {
                if actual_version != cfg.pinned_version {
                    self.set_quarantined(true);
                    return PreflightOutcome::refused(
                        "claude",
                        PreflightRefusalReason::VersionChanged,
                        Some(format!(
                            "tool_version_changed: pinned {}, found {actual_version}",
                            cfg.pinned_version
                        )),
                        now,
                    );
                }
            }
            Err(e) => {
                return PreflightOutcome::refused(
                    "claude",
                    PreflightRefusalReason::BinaryMissing,
                    Some(e.to_string()),
                    now,
                );
            }
        }

        // 4. Passing `hx doctor` record for this exact pinned version.
        match &cfg.doctor_passed_version {
            None => {
                return PreflightOutcome::refused(
                    "claude",
                    PreflightRefusalReason::DoctorMissing,
                    Some(format!(
                        "no passing hx doctor record for claude {}",
                        cfg.pinned_version
                    )),
                    now,
                );
            }
            Some(ver) if ver != &cfg.pinned_version => {
                return PreflightOutcome::refused(
                    "claude",
                    PreflightRefusalReason::DoctorFailed,
                    Some(format!(
                        "hx doctor record is for {ver}, pinned version is {}",
                        cfg.pinned_version
                    )),
                    now,
                );
            }
            Some(_) => {}
        }

        // 5. Parent environment API-key check (M1-T01k, M1-T03a, D30).
        let parent_keys = match &cfg.parent_env_override {
            Some(env_map) => scan_env_for_api_keys(env_map),
            None => scan_process_env_for_api_keys(),
        };
        if !parent_keys.is_empty() {
            return PreflightOutcome::refused(
                "claude",
                PreflightRefusalReason::ApiKeyPresent,
                Some(parent_keys.join(",")),
                now,
            );
        }

        // 6. Second barrier: allow-listed child environment API-key check.
        if let Err(AdapterError::PreflightRefused { reason, detail, .. }) =
            Self::build_leg_env(&cfg, &BTreeMap::new())
        {
            return PreflightOutcome::refused("claude", reason, detail, now);
        }

        // 7. Paid overflow attestation off (D-02, M1-T01k).
        if !cfg.overflow_attested_off {
            return PreflightOutcome::refused(
                "claude",
                PreflightRefusalReason::OverflowNotAttested,
                Some("owner attestation that paid overflow is off is missing".to_string()),
                now,
            );
        }

        // 8. Sign-in valid under worker user (D-03).
        if !cfg.signed_in {
            return PreflightOutcome::refused(
                "claude",
                PreflightRefusalReason::NotSignedIn,
                Some("worker user is not signed in to claude plan".to_string()),
                now,
            );
        }

        PreflightOutcome::ok("claude", &cfg.pinned_version, cfg.clearance, now)
    }

    fn probe_quota(&self) -> Result<Vec<QuotaProbeRow>> {
        let cfg = self.config_snapshot();
        let now = cfg.clock.now();

        match &cfg.quota_probe_mode {
            QuotaProbeMode::None => Ok(Vec::new()),
            QuotaProbeMode::Static(rows) => Ok(rows
                .iter()
                .cloned()
                .map(|mut r| {
                    r.observed_at = now;
                    r
                })
                .collect()),
            QuotaProbeMode::StatusLineFile(path) => {
                let raw = fs::read_to_string(path).map_err(|e| {
                    AdapterError::ProbeFailed(format!("failed reading status line file: {e}"))
                })?;
                parse_claude_status_line(&raw, now)
            }
            QuotaProbeMode::Usage | QuotaProbeMode::SubprocessArgs(_) => {
                let usage = USAGE.map(String::from);
                let probe_args = match &cfg.quota_probe_mode {
                    QuotaProbeMode::SubprocessArgs(args) => args.as_slice(),
                    _ => usage.as_slice(),
                };
                ensure_no_bare_flag(probe_args)?;
                let env = Self::build_leg_env(&cfg, &BTreeMap::new())?;
                let mut cmd = Command::new(&cfg.binary_path);
                cmd.args(&cfg.extra_args)
                    .args(probe_args)
                    // Not in a project: its settings could start programs.
                    .current_dir("/")
                    .env_clear()
                    .envs(env);
                let grace = Duration::from_millis(cfg.stop_grace_ms.min(2_000));
                let output = run_command_with_timeout(&mut cmd, self.probe_timeout(), grace)
                    .map_err(|e| {
                        AdapterError::ProbeFailed(format!("quota probe command failed: {e}"))
                    })?;
                if !output.status.success() {
                    return Err(AdapterError::ProbeFailed(format!(
                        "quota probe exited with {:?}: {}",
                        output.status.code(),
                        String::from_utf8_lossy(&output.stderr).trim()
                    )));
                }
                let stdout = String::from_utf8_lossy(&output.stdout);
                match cfg.quota_probe_mode {
                    QuotaProbeMode::Usage => parse_claude_usage(&stdout, now),
                    _ => parse_quota_probe_json(&stdout, "claude", now),
                }
            }
        }
    }

    fn start(&self, leg: &LegStartSpec) -> Result<SessionHandle> {
        let pf = self.preflight();
        if !pf.ok {
            return Err(AdapterError::PreflightRefused {
                tool: pf.tool,
                reason: pf.reason.unwrap_or(PreflightRefusalReason::Disabled),
                detail: pf.detail,
            });
        }

        let cfg = self.config_snapshot();
        let env = Self::build_leg_env(&cfg, &leg.pack_env)?;

        // Read brief.md prompt text so the model receives it without needing a tool call.
        let brief_path = if leg.brief.is_absolute() {
            leg.brief.clone()
        } else {
            leg.clone.join(&leg.brief)
        };
        let prompt = fs::read_to_string(&brief_path)?;

        let session_id = self.next_session_uuid(&leg.leg);
        let args = Self::build_start_args(&cfg, &prompt, &leg.model, &session_id)?;

        fs::create_dir_all(&leg.raw_dir)?;
        let raw_stdout = leg.raw_dir.join("stdout.jsonl");
        let raw_stderr = leg.raw_dir.join("stderr.txt");
        let stdout_file = File::create(&raw_stdout)?;
        let stderr_file = File::create(&raw_stderr)?;

        let mut cmd = Command::new(&cfg.binary_path);
        cmd.args(&args)
            .current_dir(&leg.clone)
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file));

        let child = spawn_in_process_group(&mut cmd)
            .map_err(|e| AdapterError::SpawnFailed(e.to_string()))?;
        let pid = child.id();
        let pgid = pid;
        let started_at = cfg.clock.now();

        self.children
            .lock()
            .expect("children mutex poisoned")
            .insert(pid, child);

        Ok(SessionHandle {
            leg: leg.leg.clone(),
            tool: "claude".to_string(),
            tool_version: cfg.pinned_version,
            pid,
            pgid,
            session: Some(session_id),
            clone: leg.clone.clone(),
            raw_stdout,
            raw_stderr,
            started_at,
            stopped_by_harness: None,
            exit_code: None,
            signal: None,
            pack_env: leg.pack_env.clone(),
        })
    }

    fn events(&self, handle: &SessionHandle) -> Result<ParsedStream> {
        let cfg = self.config_snapshot();
        let stdout_raw = if handle.raw_stdout.exists() {
            String::from_utf8_lossy(&fs::read(&handle.raw_stdout)?).into_owned()
        } else {
            String::new()
        };
        let stderr_raw = if handle.raw_stderr.exists() {
            String::from_utf8_lossy(&fs::read(&handle.raw_stderr)?).into_owned()
        } else {
            String::new()
        };
        Ok(parse_claude_stream(
            &stdout_raw,
            &stderr_raw,
            handle.exit_code,
            handle.signal,
            cfg.clock.as_ref(),
        ))
    }

    fn resume(&self, handle: &SessionHandle, msg: &str) -> Result<SessionHandle> {
        let session_id = handle
            .session
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AdapterError::ResumeFailed("cannot resume handle without session id".to_string())
            })?;

        let pf = self.preflight();
        if !pf.ok {
            return Err(AdapterError::PreflightRefused {
                tool: pf.tool,
                reason: pf.reason.unwrap_or(PreflightRefusalReason::Disabled),
                detail: pf.detail,
            });
        }

        let cfg = self.config_snapshot();
        let env = Self::build_leg_env(&cfg, &handle.pack_env)?;
        let args = Self::build_resume_args(&cfg, session_id, msg)?;

        let raw_dir = handle
            .raw_stdout
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let (resume_stdout, stdout_file, resume_stderr, stderr_file) =
            allocate_resume_audit_files(&raw_dir)?;

        let mut cmd = Command::new(&cfg.binary_path);
        cmd.args(&args)
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file));
        if !handle.clone.as_os_str().is_empty() {
            cmd.current_dir(&handle.clone);
        }

        let child = spawn_in_process_group(&mut cmd)
            .map_err(|e| AdapterError::ResumeFailed(e.to_string()))?;
        let pid = child.id();
        let pgid = pid;
        let started_at = cfg.clock.now();

        self.children
            .lock()
            .expect("children mutex poisoned")
            .insert(pid, child);

        Ok(SessionHandle {
            leg: handle.leg.clone(),
            tool: "claude".to_string(),
            tool_version: cfg.pinned_version,
            pid,
            pgid,
            session: Some(session_id.to_string()),
            clone: handle.clone.clone(),
            raw_stdout: resume_stdout,
            raw_stderr: resume_stderr,
            started_at,
            stopped_by_harness: None,
            exit_code: None,
            signal: None,
            pack_env: handle.pack_env.clone(),
        })
    }

    fn stop(&self, handle: &mut SessionHandle, reason: StopReason) -> Result<()> {
        let cfg = self.config_snapshot();
        handle.stopped_by_harness = Some(reason);
        let grace = Duration::from_millis(cfg.stop_grace_ms);

        // Extract tracked Child before signalling so the group leader is reaped exclusively
        // via `child.try_wait()` (preserving real `ExitStatus` without ECHILD/PID-reuse).
        let tracked_child = self
            .children
            .lock()
            .expect("children mutex poisoned")
            .remove(&handle.pid);
        if let Some(mut child) = tracked_child {
            let (_gone, status) = stop_child_process_group(&mut child, handle.pgid, grace);
            if let Some(st) = status {
                handle.exit_code = st.code();
                handle.signal = exit_status_signal(&st);
            }
        } else {
            let _ = stop_process_group(handle.pgid, grace);
        }
        Ok(())
    }

    fn try_wait(&self, handle: &mut SessionHandle) -> Result<bool> {
        self.wait_for_exit(handle, Duration::ZERO)
    }

    fn classify(&self, handle: &SessionHandle, ctx: &ClassifyContext) -> Result<EndClass> {
        let cfg = self.config_snapshot();
        let parsed = self.events(handle)?;
        let stderr = if handle.raw_stderr.exists() {
            fs::read_to_string(&handle.raw_stderr)?
        } else {
            String::new()
        };

        // Call `probe_quota()` only when caller didn't supply one AND stream leaves it undecided.
        let quota_probe = match &ctx.quota_probe {
            Some(rows) => Some(rows.clone()),
            None if needs_quota_probe(&parsed) => self.probe_quota().ok(),
            None => None,
        };

        let input = ClassifyInput {
            parsed,
            stderr,
            exit_code: handle.exit_code,
            signal: handle.signal,
            stopped_by_harness: handle.stopped_by_harness,
            artifact_valid: ctx.artifact_valid,
            parked_waiting: ctx.parked_waiting,
            quota_probe,
            context_limit_tokens: cfg.context_limit_tokens,
        };
        Ok(classify_pure(&input))
    }
}

/// Ensures `--bare` NEVER appears in any argument list (D30).
pub fn ensure_no_bare_flag(args: &[String]) -> Result<()> {
    for arg in args {
        if arg == "--bare" || arg.starts_with("--bare=") {
            return Err(AdapterError::InvalidConfig(
                "--bare is strictly forbidden by D30 (bypasses plan sign-in and uses API keys)"
                    .to_string(),
            ));
        }
    }
    Ok(())
}

/// Extracts the leading version token from `<tool> --version` stdout (e.g. `"2.1.358 (Claude Code)"` -> `"2.1.358"`).
pub fn extract_version_token(version_stdout: &str) -> String {
    let trimmed = version_stdout.trim();
    for tok in trimmed.split_whitespace() {
        let candidate = tok.trim_start_matches('v');
        if candidate.chars().next().is_some_and(|c| c.is_ascii_digit()) && candidate.contains('.') {
            return candidate.to_string();
        }
    }
    trimmed.to_string()
}

/// Parses Claude's `stream-json` raw stdout + stderr into a normalised stream (`06-adapters.md` §4.1).
///
/// Every `NormalEvent.ts` is stamped using `clock.now()`; vendor timestamps are never trusted.
/// Malformed lines are counted and skipped without crashing. Limit text quoted inside ordinary
/// assistant prose is emitted as `Text`, never misclassified as a `Limit`.
pub fn parse_claude_stream(
    raw_stdout: &str,
    raw_stderr: &str,
    exit_code: Option<i32>,
    signal: Option<i32>,
    clock: &dyn Clock,
) -> ParsedStream {
    let mut parsed = ParsedStream::default();
    let mut seq = 0u64;
    let mut saw_end = false;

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

        let event_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        match event_type {
            "system" => {
                let subtype = val.get("subtype").and_then(Value::as_str).unwrap_or("");
                if let Some(sid) = val.get("session_id").and_then(Value::as_str) {
                    parsed.session_id = Some(sid.to_string());
                }
                if subtype == "api_retry" {
                    let err_kind = val.get("error").and_then(Value::as_str).unwrap_or("");
                    if err_kind == "rate_limit" {
                        if let Some(ul) = val.get("usage_limit").and_then(Value::as_object) {
                            let resets_at = ul.get("resets_at").and_then(parse_timestamp_value);
                            let window = ul
                                .get("rate_limit_type")
                                .and_then(Value::as_str)
                                .map(map_claude_window_name);
                            let raw_text = val
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("system/api_retry rate_limit")
                                .to_string();

                            parsed.quota_samples.push(QuotaProbeRow {
                                provider: "claude".to_string(),
                                window: window.clone().unwrap_or_else(|| "week".to_string()),
                                used_fraction: None,
                                resets_at,
                                window_duration_secs: None,
                                source: "system/api_retry".to_string(),
                                observed_at: clock.now(),
                            });

                            push_event(NormalEventKind::Limit {
                                what: LimitWhat::Quota,
                                window,
                                used: None,
                                resets_at,
                                raw_text,
                            });
                        } else {
                            let raw_text = val
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("system/api_retry rate_limit (no usage_limit)")
                                .to_string();
                            push_event(NormalEventKind::Limit {
                                what: LimitWhat::Unknown,
                                window: None,
                                used: None,
                                resets_at: None,
                                raw_text,
                            });
                        }
                    } else {
                        parsed.unmapped_lines += 1;
                    }
                } else if subtype != "init" {
                    parsed.unmapped_lines += 1;
                }
            }

            "rate_limit_event" => {
                if let Some(info) = val.get("rate_limit_info").and_then(Value::as_object) {
                    let status = info
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let resets_at = info
                        .get("resetsAt")
                        .or_else(|| info.get("resets_at"))
                        .and_then(parse_timestamp_value);
                    let utilization = info
                        .get("utilization")
                        .and_then(Value::as_f64)
                        .map(|u| if u > 1.0 { u / 100.0 } else { u }.clamp(0.0, 1.0));
                    let window = info
                        .get("rateLimitType")
                        .or_else(|| info.get("rate_limit_type"))
                        .or_else(|| info.get("window"))
                        .and_then(Value::as_str)
                        .map(map_claude_window_name)
                        .unwrap_or_else(|| "week".to_string());

                    parsed.quota_samples.push(QuotaProbeRow {
                        provider: "claude".to_string(),
                        window: window.clone(),
                        used_fraction: utilization,
                        resets_at,
                        window_duration_secs: None,
                        source: "rate_limit_event".to_string(),
                        observed_at: clock.now(),
                    });

                    let is_limited = status == "rejected"
                        || status == "rate_limited"
                        || status == "limited"
                        || status == "exceeded"
                        || utilization.is_some_and(|u| u >= 1.0);
                    if is_limited {
                        push_event(NormalEventKind::Limit {
                            what: LimitWhat::Quota,
                            window: Some(window),
                            used: utilization,
                            resets_at,
                            raw_text: format!("rate_limit_event status={status}"),
                        });
                    }
                } else {
                    parsed.unmapped_lines += 1;
                }
            }

            "status_line" => {
                if let Ok(rows) = parse_claude_status_line_value(&val, clock.now()) {
                    parsed.quota_samples.extend(rows);
                } else {
                    parsed.unmapped_lines += 1;
                }
            }

            "assistant" => {
                if let Some(sid) = val.get("session_id").and_then(Value::as_str) {
                    parsed.session_id = Some(sid.to_string());
                }
                if let Some(msg) = val.get("message").and_then(Value::as_object) {
                    if let Some(contents) = msg.get("content").and_then(Value::as_array) {
                        for block in contents {
                            let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
                            match btype {
                                "text" => {
                                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                                        // Normal model prose: NEVER parse quoted limit strings as limits!
                                        push_event(NormalEventKind::Text {
                                            chars: text.chars().count(),
                                            text: text.to_string(),
                                        });
                                    }
                                }
                                "tool_use" => {
                                    let name = block
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .unwrap_or("unknown")
                                        .to_string();
                                    let summary = summarize_tool_input(block.get("input"));
                                    push_event(NormalEventKind::Tool {
                                        name,
                                        phase: ToolPhase::Start,
                                        ok: None,
                                        denied: false,
                                        summary,
                                    });
                                }
                                _ => {}
                            }
                        }
                    }
                    if let Some(usage) = msg.get("usage").and_then(extract_token_counts) {
                        if !usage.is_empty() {
                            push_event(NormalEventKind::Usage {
                                tokens: usage,
                                cumulative: false,
                            });
                        }
                    }
                }
                // Check for envelope-level error (distinct from normal assistant prose). It comes
                // after the text of the same message, which is then the tool's own and not the model's.
                if let Some(err_str) = val.get("error").and_then(Value::as_str) {
                    parsed.last_error = Some(err_str.to_string());
                    classify_error_text_into(
                        err_str,
                        clock.now(),
                        &mut parsed.auth_error,
                        &mut parsed.refused_error,
                        &mut parsed.context_error,
                        &mut push_event,
                    );
                }
            }

            "user" => {
                if let Some(contents) = val
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                {
                    let mut matched_any = false;
                    for block in contents {
                        if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                            matched_any = true;
                            let name = block
                                .get("tool_name")
                                .or_else(|| block.get("tool_use_id"))
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_string();
                            let is_error = block
                                .get("is_error")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let summary = summarize_tool_result(block.get("content"));
                            push_event(NormalEventKind::Tool {
                                name,
                                phase: ToolPhase::End,
                                ok: Some(!is_error),
                                denied: false,
                                summary,
                            });
                        }
                    }
                    if !matched_any {
                        parsed.unmapped_lines += 1;
                    }
                } else {
                    parsed.unmapped_lines += 1;
                }
            }

            "result" => {
                saw_end = true;
                if let Some(sid) = val.get("session_id").and_then(Value::as_str) {
                    parsed.session_id = Some(sid.to_string());
                }

                // 1. Permission denials (`DENIED`).
                if let Some(denials) = val.get("permission_denials").and_then(Value::as_array) {
                    for denial in denials {
                        let name = denial
                            .get("tool_name")
                            .or_else(|| denial.get("tool"))
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .to_string();
                        let summary = denial
                            .get("reason")
                            .or_else(|| denial.get("tool_input").and_then(|v| v.get("command")))
                            .and_then(Value::as_str)
                            .unwrap_or("permission denied")
                            .to_string();
                        push_event(NormalEventKind::Tool {
                            name,
                            phase: ToolPhase::End,
                            ok: Some(false),
                            denied: true,
                            summary,
                        });
                    }
                }

                // 2. Cumulative usage tokens if reported on result.
                if let Some(usage) = val.get("usage").and_then(extract_token_counts) {
                    if !usage.is_empty() {
                        push_event(NormalEventKind::Usage {
                            tokens: usage,
                            cumulative: true,
                        });
                    }
                }

                // 3. D31: `is_error: true` even when `subtype == "success"` MUST be inspected,
                //    AND any `subtype` starting with `"error"` (e.g. `error_max_turns`) marks the
                //    result as an error even when `is_error` is omitted or `false`.
                let subtype = val.get("subtype").and_then(Value::as_str).map(String::from);
                let is_error = val
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || subtype.as_deref().is_some_and(|s| s.starts_with("error"));

                if is_error {
                    let mut err_texts = Vec::new();
                    if let Some(r) = val.get("result").and_then(Value::as_str) {
                        err_texts.push(r.to_string());
                    }
                    if let Some(e) = val.get("error").and_then(Value::as_str) {
                        err_texts.push(e.to_string());
                    }
                    if let Some(arr) = val.get("errors").and_then(Value::as_array) {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                err_texts.push(s.to_string());
                            }
                        }
                    }
                    for txt in err_texts {
                        parsed.last_error = Some(txt.clone());
                        classify_error_text_into(
                            &txt,
                            clock.now(),
                            &mut parsed.auth_error,
                            &mut parsed.refused_error,
                            &mut parsed.context_error,
                            &mut push_event,
                        );
                    }
                }

                push_event(NormalEventKind::End {
                    exit_code,
                    signal,
                    reported: subtype,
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
                    classify_error_text_into(
                        err_txt,
                        clock.now(),
                        &mut parsed.auth_error,
                        &mut parsed.refused_error,
                        &mut parsed.context_error,
                        &mut push_event,
                    );
                }
            }

            _ => {
                parsed.unmapped_lines += 1;
            }
        }
    }

    // Scan stderr for vendor-level diagnostics (limits, auth, refusals, soft denials).
    for err_line in raw_stderr.lines() {
        let trimmed = err_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("tool call denied") || lower.contains("permission denied for tool") {
            push_event(NormalEventKind::Tool {
                name: "stderr".to_string(),
                phase: ToolPhase::End,
                ok: Some(false),
                denied: true,
                summary: trimmed.to_string(),
            });
            continue;
        }
        classify_error_text_into(
            trimmed,
            clock.now(),
            &mut parsed.auth_error,
            &mut parsed.refused_error,
            &mut parsed.context_error,
            &mut push_event,
        );
    }

    // If no `result` line was seen (e.g. SIGTERM exit 143 or crash), append a synthetic `end`.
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

/// Parses Claude status-line JSON (`rate_limits.five_hour`, `rate_limits.seven_day`) into quota rows.
pub fn parse_claude_status_line(raw_json: &str, now: DateTime<Utc>) -> Result<Vec<QuotaProbeRow>> {
    let val: Value = serde_json::from_str(raw_json)?;
    parse_claude_status_line_value(&val, now)
}

fn parse_claude_status_line_value(val: &Value, now: DateTime<Utc>) -> Result<Vec<QuotaProbeRow>> {
    let rl = val
        .get("rate_limits")
        .and_then(Value::as_object)
        .ok_or_else(|| AdapterError::ProbeFailed("missing rate_limits object".to_string()))?;

    let mut rows = Vec::new();
    for (raw_win, entry) in rl {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let used = obj
            .get("used_percentage")
            .and_then(Value::as_f64)
            .map(|p| (p / 100.0).clamp(0.0, 1.0))
            .or_else(|| {
                obj.get("used_fraction")
                    .and_then(Value::as_f64)
                    .map(|u| u.clamp(0.0, 1.0))
            });
        let resets_at = obj.get("resets_at").and_then(parse_timestamp_value);
        rows.push(QuotaProbeRow {
            provider: "claude".to_string(),
            window: map_claude_window_name(raw_win),
            used_fraction: used,
            resets_at,
            window_duration_secs: None,
            source: "status line".to_string(),
            observed_at: now,
        });
    }
    Ok(rows)
}

/// Reads the answer to `/usage`: how full each limit of the plan is, and whether usage beyond the
/// plan would be billed. A limit for one model says nothing about the others and is left out.
pub fn parse_claude_usage(stream: &str, now: DateTime<Utc>) -> Result<Vec<QuotaProbeRow>> {
    let mut lines = stream
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok());
    let limits = lines
        .find_map(|mut line| Some(line.get_mut("usage_report")?.get_mut("rate_limits")?.take()))
        .ok_or_else(|| AdapterError::ProbeFailed("/usage gave no report".to_string()))?;
    let mut rows = Vec::new();
    for limit in limits["limits"].as_array().into_iter().flatten() {
        let has_scope = !limit["scope"].is_null();
        let name = limit["kind"].as_str().or(limit["group"].as_str());
        if let (false, Some(name)) = (has_scope, name) {
            rows.push(QuotaProbeRow {
                provider: "claude".to_string(),
                window: name.to_string(),
                used_fraction: limit["percent"]
                    .as_f64()
                    .map(|p| (p / 100.0).clamp(0.0, 1.0)),
                resets_at: parse_timestamp_or_relative(&limit["resets_at"], now),
                window_duration_secs: None,
                source: "usage".to_string(),
                observed_at: now,
            });
        }
    }
    if limits["extra_usage"]["is_enabled"] == true {
        rows.push(QuotaProbeRow::paid_usage("claude", now));
    }
    Ok(rows)
}

/// Parses generic quota probe JSON array (used by `hx-stub --quota-probe`).
pub fn parse_quota_probe_json(
    raw_json: &str,
    default_provider: &str,
    now: DateTime<Utc>,
) -> Result<Vec<QuotaProbeRow>> {
    let val: Value = serde_json::from_str(raw_json)?;
    let arr = val.as_array().ok_or_else(|| {
        AdapterError::ProbeFailed("quota probe output is not a JSON array".to_string())
    })?;
    let mut rows = Vec::new();
    for item in arr {
        let obj = item
            .as_object()
            .ok_or_else(|| AdapterError::ProbeFailed("quota entry is not an object".to_string()))?;
        let provider = obj
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or(default_provider)
            .to_string();
        let window = obj
            .get("window")
            .and_then(Value::as_str)
            .ok_or_else(|| AdapterError::ProbeFailed("quota entry missing window".to_string()))?
            .to_string();
        let used_fraction = obj.get("used_fraction").and_then(Value::as_f64);
        let resets_at = obj
            .get("resets_at")
            .and_then(|v| parse_timestamp_or_relative(v, now));
        let window_duration_secs = obj.get("window_duration_secs").and_then(Value::as_i64);
        let source = obj
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("probe")
            .to_string();
        rows.push(QuotaProbeRow {
            provider,
            window,
            used_fraction,
            resets_at,
            window_duration_secs,
            source,
            observed_at: now,
        });
    }
    Ok(rows)
}

/// Maps Claude's internal window names to the canonical window names in `07-quota.md` §2.1.
pub fn map_claude_window_name(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "seven_day" | "weekly" | "week" | "7d" => "week".to_string(),
        "five_hour" | "session" | "5h" => "five_hour".to_string(),
        other => other.to_string(),
    }
}

fn classify_error_text_into<F>(
    text: &str,
    now: DateTime<Utc>,
    auth_error: &mut Option<String>,
    refused_error: &mut Option<String>,
    context_error: &mut Option<String>,
    push_event: &mut F,
) where
    F: FnMut(NormalEventKind),
{
    let lower = text.to_ascii_lowercase();

    // 1. Auth failures
    if lower.contains("not logged in")
        || lower.contains("please run /login")
        || lower.contains("oauth token expired")
        || lower.contains("login expired")
        || lower.contains("authentication_error")
        || lower.contains("authentication_failed")
        || lower.contains("authentication failed")
        || lower.contains("invalid_api_key")
        || lower.contains("sign-in expired")
        || lower.contains("session token revoked")
    {
        if auth_error.is_none() {
            *auth_error = Some(text.to_string());
        }
        return;
    }

    // 2. Documented Claude throttle text (`06-adapters.md` §3.1)
    if lower.contains("server is temporarily limiting requests")
        || lower.contains("not your usage limit")
        || lower.contains("exceeded retry limit, last status: 429")
    {
        push_event(NormalEventKind::Limit {
            what: LimitWhat::Throttle,
            window: None,
            used: None,
            resets_at: None,
            raw_text: text.to_string(),
        });
        return;
    }

    // 3. Documented Claude plan-limit text (`06-adapters.md` §3.1, §4.1)
    if lower.contains("you've hit your") && lower.contains("limit") {
        let window = detect_window_from_limit_text(&lower);
        let resets_at = parse_claude_limit_reset_text(text, now);
        push_event(NormalEventKind::Limit {
            what: LimitWhat::Quota,
            window,
            used: Some(1.0),
            resets_at,
            raw_text: text.to_string(),
        });
        return;
    }

    // 4. Bare 429 / RESOURCE_EXHAUSTED (undecided between quota, context, and throttle)
    if lower.contains("resource_exhausted")
        || lower.contains("code 429")
        || lower.contains("http 429")
        || lower.contains("status 429")
        || lower.contains("too many requests")
        || lower == "rate_limit"
    {
        push_event(NormalEventKind::Limit {
            what: LimitWhat::Unknown,
            window: None,
            used: None,
            resets_at: None,
            raw_text: text.to_string(),
        });
        return;
    }

    // 5. Explicit context-too-large errors
    if lower.contains("prompt is too long")
        || lower.contains("context_length_exceeded")
        || lower.contains("context window exceeded")
        || lower.contains("too many input tokens")
    {
        if context_error.is_none() {
            *context_error = Some(text.to_string());
        }
        return;
    }

    // 6. Safeguard / policy refusal
    if (lower.contains("usage policy")
        || lower.contains("content_policy")
        || lower.contains("safeguard refusal")
        || lower.contains("refused by safety")
        || lower.contains("i cannot assist with that request due to safety"))
        && refused_error.is_none()
    {
        *refused_error = Some(text.to_string());
    }
}

fn detect_window_from_limit_text(lower: &str) -> Option<String> {
    if lower.contains("weekly limit") {
        Some("week".to_string())
    } else if lower.contains("session limit") || lower.contains("five-hour") {
        Some("five_hour".to_string())
    } else if lower.contains("opus limit") {
        Some("opus".to_string())
    } else if lower.contains("sonnet limit") {
        Some("sonnet".to_string())
    } else if lower.contains("fable limit") {
        Some("fable".to_string())
    } else {
        None
    }
}

/// Parses the reset time from Claude's documented limit texts:
/// - `"You've hit your session limit · resets 3:45pm"`
/// - `"You've hit your session limit · resets 3:45 pm"`
/// - `"You've hit your weekly limit · resets Mon 12:00am"`
/// - `"You've hit your Opus limit · resets 5:00pm"`
///
/// Interprets a wall-clock time without an explicit timezone in the host's local timezone
/// (`06-adapters.md` §4.1) as the next strictly-future occurrence after `now`. Explicit
/// timezone tokens (`UTC`, `GMT`, `Z`, or fixed offsets like `-08:00`) are honored when present.
pub fn parse_claude_limit_reset_text(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    parse_claude_limit_reset_text_in_tz(text, now, &Local)
}

/// Timezone-parameterized version of `parse_claude_limit_reset_text` (also used by deterministic
/// tests across arbitrary offsets).
pub fn parse_claude_limit_reset_text_in_tz<Tz: TimeZone>(
    text: &str,
    now: DateTime<Utc>,
    default_tz: &Tz,
) -> Option<DateTime<Utc>> {
    let lower = text.to_ascii_lowercase();
    let idx = lower.find("resets ")?;
    let after = text[idx + "resets ".len()..].trim();
    // Trim trailing punctuation like `.` or `)`
    let after = after.trim_end_matches(['.', ')', ']', ';']);

    // Check RFC3339 first.
    if let Ok(dt) = DateTime::parse_from_rfc3339(after.split_whitespace().next().unwrap_or(after)) {
        return Some(dt.with_timezone(&Utc));
    }

    // Check relative duration like "in 81h51m32s" or "in 2h".
    if let Some(rest) = after.strip_prefix("in ") {
        let tok = rest.split_whitespace().next().unwrap_or("");
        if let Some(dur) = parse_relative_duration(tok) {
            return Some(now + dur);
        }
    }

    let tokens: Vec<&str> = after.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    let (target_weekday, rest_idx) = if let Some(wd) = parse_weekday(tokens[0]) {
        if tokens.len() < 2 {
            return None;
        }
        (Some(wd), 1)
    } else {
        (None, 0)
    };

    // Join space-separated `"3:45 pm"` / `"11:00 am"` tokens.
    let (time_joined, tz_idx) = if rest_idx + 1 < tokens.len()
        && matches!(
            tokens[rest_idx + 1]
                .to_ascii_lowercase()
                .trim_matches(['.', ',', '(', ')']),
            "am" | "pm"
        ) {
        (
            format!(
                "{}{}",
                tokens[rest_idx],
                tokens[rest_idx + 1].trim_matches(['.', ',', '(', ')'])
            ),
            rest_idx + 2,
        )
    } else {
        (
            tokens[rest_idx]
                .trim_matches(['.', ',', '(', ')'])
                .to_string(),
            rest_idx + 1,
        )
    };

    let time = parse_12h_or_24h_time(&time_joined)?;

    // Honor an explicit timezone token if provided (e.g. `UTC`, `GMT`, `Z`, `-08:00`, `+0530`).
    if let Some(tz_tok) = tokens.get(tz_idx) {
        let cleaned = tz_tok.trim_matches(['(', ')', '.', ',', ';']);
        let tz_lower = cleaned.to_ascii_lowercase();
        if matches!(tz_lower.as_str(), "utc" | "gmt" | "z") {
            return resolve_next_wall_clock(target_weekday, time, now, &Utc);
        }
        if let Some(offset) = parse_fixed_tz_offset(cleaned) {
            return resolve_next_wall_clock(target_weekday, time, now, &offset);
        }
    }

    resolve_next_wall_clock(target_weekday, time, now, default_tz)
}

fn parse_fixed_tz_offset(tok: &str) -> Option<FixedOffset> {
    let s = tok
        .strip_prefix("UTC")
        .or_else(|| tok.strip_prefix("GMT"))
        .unwrap_or(tok);
    let sign = match s.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let rest = &s[1..];
    let (h_str, m_str) = if let Some((h, m)) = rest.split_once(':') {
        (h, m)
    } else if rest.len() == 4 {
        (&rest[..2], &rest[2..])
    } else if rest.len() == 2 {
        (rest, "00")
    } else {
        return None;
    };
    let hours: i32 = h_str.parse().ok()?;
    let mins: i32 = m_str.parse().ok()?;
    if hours > 23 || mins > 59 {
        return None;
    }
    let total_secs = sign * (hours * 3600 + mins * 60);
    FixedOffset::east_opt(total_secs)
}

fn resolve_next_wall_clock<Tz: TimeZone>(
    target_weekday: Option<Weekday>,
    time: NaiveTime,
    now: DateTime<Utc>,
    tz: &Tz,
) -> Option<DateTime<Utc>> {
    let now_local = now.with_timezone(tz);
    let today = now_local.date_naive();

    let resolve_local = |naive: chrono::NaiveDateTime| -> Option<DateTime<Utc>> {
        match tz.from_local_datetime(&naive) {
            LocalResult::Single(dt) => Some(dt.with_timezone(&Utc)),
            LocalResult::Ambiguous(first, second) => {
                let first_utc = first.with_timezone(&Utc);
                if first_utc > now {
                    Some(first_utc)
                } else {
                    Some(second.with_timezone(&Utc))
                }
            }
            LocalResult::None => {
                // Spring-forward DST gap: step forward 1 hour to the next valid local instant.
                let shifted = naive + chrono::Duration::hours(1);
                tz.from_local_datetime(&shifted)
                    .earliest()
                    .map(|dt| dt.with_timezone(&Utc))
            }
        }
    };

    if let Some(wd) = target_weekday {
        for day_offset in 0..=7 {
            let candidate_date = today + chrono::Duration::days(day_offset);
            if candidate_date.weekday() == wd {
                if let Some(candidate) = resolve_local(candidate_date.and_time(time)) {
                    if candidate > now {
                        return Some(candidate);
                    }
                }
            }
        }
        None
    } else {
        for day_offset in 0..=2 {
            let candidate_date = today + chrono::Duration::days(day_offset);
            if let Some(candidate) = resolve_local(candidate_date.and_time(time)) {
                if candidate > now {
                    return Some(candidate);
                }
            }
        }
        None
    }
}

fn parse_weekday(tok: &str) -> Option<Weekday> {
    let lower = tok.to_ascii_lowercase();
    match lower.trim_end_matches(',') {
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

/// Parses a JSON value representing a Unix timestamp (seconds) or RFC 3339 string.
pub fn parse_timestamp_value(val: &Value) -> Option<DateTime<Utc>> {
    if let Some(secs) = val.as_i64() {
        return DateTime::<Utc>::from_timestamp(secs, 0);
    }
    if let Some(s) = val.as_str() {
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return Some(dt.with_timezone(&Utc));
        }
        if let Ok(secs) = s.parse::<i64>() {
            return DateTime::<Utc>::from_timestamp(secs, 0);
        }
    }
    None
}

/// Parses an absolute timestamp OR a relative offset string like `"+96h"`, `"+30m"`, `"+1h30m"`.
pub fn parse_timestamp_or_relative(val: &Value, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if let Some(s) = val.as_str() {
        if let Some(rest) = s.strip_prefix('+') {
            if let Some(dur) = parse_relative_duration(rest) {
                return Some(now + dur);
            }
        }
        if let Some(rest) = s.strip_prefix('-') {
            if let Some(dur) = parse_relative_duration(rest) {
                return Some(now - dur);
            }
        }
    }
    parse_timestamp_value(val)
}

/// Parses compound durations like `"96h"`, `"30m"`, `"81h51m32s"`, `"7d"`.
/// Uses checked arithmetic and `Duration::try_seconds` so malicious or corrupted inputs never panic.
pub fn parse_relative_duration(s: &str) -> Option<chrono::Duration> {
    let mut total_secs: i64 = 0;
    let mut num_buf = String::new();
    let mut saw_unit = false;

    for ch in s.chars() {
        if ch.is_ascii_digit() {
            num_buf.push(ch);
        } else if !num_buf.is_empty() {
            let n: i64 = num_buf.parse().ok()?;
            num_buf.clear();
            saw_unit = true;
            let multiplier: i64 = match ch {
                'd' => 86_400,
                'h' => 3_600,
                'm' => 60,
                's' => 1,
                _ => return None,
            };
            let delta = n.checked_mul(multiplier)?;
            total_secs = total_secs.checked_add(delta)?;
        } else {
            return None;
        }
    }
    if !num_buf.is_empty() || !saw_unit {
        return None;
    }
    chrono::Duration::try_seconds(total_secs)
}

fn extract_token_counts(val: &Value) -> Option<TokenCounts> {
    let obj = val.as_object()?;
    let tokens = TokenCounts {
        input: obj
            .get("input_tokens")
            .or_else(|| obj.get("input"))
            .and_then(Value::as_u64),
        cached_input: obj
            .get("cache_read_input_tokens")
            .or_else(|| obj.get("cached_input"))
            .and_then(Value::as_u64),
        cache_creation: obj
            .get("cache_creation_input_tokens")
            .or_else(|| obj.get("cache_creation"))
            .and_then(Value::as_u64),
        output: obj
            .get("output_tokens")
            .or_else(|| obj.get("output"))
            .and_then(Value::as_u64),
        reasoning: obj
            .get("reasoning_tokens")
            .or_else(|| obj.get("reasoning"))
            .and_then(Value::as_u64),
    };
    Some(tokens)
}

fn summarize_tool_input(input: Option<&Value>) -> String {
    let Some(v) = input else {
        return String::new();
    };
    if let Some(cmd) = v.get("command").and_then(Value::as_str) {
        return truncate_str(cmd, 120);
    }
    if let Some(path) = v
        .get("file_path")
        .or_else(|| v.get("path"))
        .and_then(Value::as_str)
    {
        return truncate_str(path, 120);
    }
    truncate_str(&v.to_string(), 120)
}

fn summarize_tool_result(content: Option<&Value>) -> String {
    let Some(v) = content else {
        return String::new();
    };
    if let Some(s) = v.as_str() {
        return truncate_str(s, 120);
    }
    truncate_str(&v.to_string(), 120)
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}
