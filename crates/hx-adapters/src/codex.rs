//! OpenAI Codex CLI adapter (M2-02, `06-adapters.md` §5, `EVIDENCE.md` §4.2).
//!
//! Implements the seven-operation `Adapter` contract for `codex`:
//! - `codex exec --json --sandbox workspace-write` for legs (never `--cloud`, `--env`, `--full-auto`, `--bare`)
//! - `codex exec resume <SESSION_ID>` inside one leg only (session id read from the stream)
//! - `account/rateLimits/read` via `codex app-server` JSON-RPC between legs for quota probing,
//!   after the handshake that the server asks for
//! - Serial sign-in enforcement (never shares `auth.json` across concurrent legs or probes, D4)
//! - Configurable subagent thread cap (D-12), web search disabled for `private` legs (D-13)
//! - Strict allow-list environment (D30) and raw stdout/stderr audit capture.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, NaiveTime, TimeZone, Utc, Weekday};
use serde_json::{json, Value};

use crate::adapter::{
    allocate_resume_audit_files, classify_pure, exit_status_signal, is_process_group_alive,
    needs_quota_probe, read_bounded_to_eof, run_command_with_timeout, spawn_in_process_group,
    stop_child_process_group, stop_process_group, Adapter, ClassifyContext, ClassifyInput,
    DEFAULT_PROBE_TIMEOUT_MS,
};
use crate::claude::{
    extract_version_token, parse_quota_probe_json, parse_relative_duration, parse_timestamp_value,
    DEFAULT_STOP_GRACE_MS,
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
use crate::wall::SANDBOX_EXEC;

/// Default pinned Codex version from `docs/spec/06-adapters.md` & `docs/EVIDENCE.md` §4.2.
pub const DEFAULT_CODEX_VERSION: &str = "0.177.4";

/// Default subagent thread cap for Codex (D-12: capped so total sessions stay within ceiling).
pub const DEFAULT_CODEX_MAX_SUBAGENT_THREADS: u32 = 1;

/// How long the app server may take to end by itself before it is stopped.
const APP_SERVER_END_WAIT: Duration = Duration::from_secs(5);

/// How `CodexAdapter::probe_quota()` reads rate limits between legs (`06-adapters.md` §5.2).
#[derive(Debug, Clone)]
pub enum CodexQuotaProbeMode {
    /// Spawns `<binary> [extra_args...] app-server`, does the handshake, sends one
    /// `account/rateLimits/read` request, parses the response, and lets the process end.
    /// Never starts a thread/turn and never calls `account/rateLimitResetCredit/consume`.
    AppServer,
    /// Runs `<binary> [extra_args...] <probe_args...>` and parses generic quota JSON rows.
    SubprocessArgs(Vec<String>),
    /// Returns static readings (for pure unit/replay tests).
    Static(Vec<QuotaProbeRow>),
    /// No external probe source configured.
    None,
}

/// Configuration for `CodexAdapter` (`06-adapters.md` §5).
#[derive(Clone)]
pub struct CodexAdapterConfig {
    /// Path to the pinned `codex` binary (or `hx-stub` in tests).
    pub binary_path: PathBuf,
    /// Pinned semantic version expected from `<binary> --version` (e.g. `"0.177.4"`).
    pub pinned_version: String,
    /// Optional expected lowercase SHA-256 hex digest of the binary (`06-adapters.md` §8).
    pub pinned_sha256: Option<String>,
    /// Version for which `hx doctor` passed (`None` -> `DoctorMissing`).
    pub doctor_passed_version: Option<String>,
    /// Owner attestation that paid overflow / automatic credit spend is off (D-02).
    pub overflow_attested_off: bool,
    /// Whether the worker sign-in works under the worker OS user (D-03).
    pub signed_in: bool,
    /// Adapter quarantine flag (set on version drift or `DENIED`).
    pub quarantined: bool,
    /// Provider disabled flag (set on `AUTH` or by owner).
    pub disabled: bool,
    /// Highest confidentiality class cleared for Codex (`Open` or `Private`).
    pub clearance: Clearance,
    /// Subagent thread cap passed via `-c agents.max_threads=<n>` (D-12).
    pub max_subagent_threads: u32,
    /// Disables web search for `private` legs (`-c web_search="disabled"`, D-13).
    pub disable_web_search: bool,
    /// hx's own wall is around the tool, so the tool's own sandbox is off: macOS refuses a sandbox
    /// inside a sandbox. Refused unless `binary_path` is `sandbox-exec`.
    pub closed_by_hx: bool,
    /// Base allow-listed environment configuration (`06-adapters.md` §2.8).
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
    /// Optional input-token limit for bare-429 `CONTEXT` vs `THROTTLE` classification.
    pub context_limit_tokens: Option<u64>,
    /// Quota probe source (runs strictly between legs, never during an active leg).
    pub quota_probe_mode: CodexQuotaProbeMode,
    /// Harness clock (never vendor-printed timestamps).
    pub clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for CodexAdapterConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexAdapterConfig")
            .field("binary_path", &self.binary_path)
            .field("pinned_version", &self.pinned_version)
            .field("pinned_sha256", &self.pinned_sha256)
            .field("doctor_passed_version", &self.doctor_passed_version)
            .field("overflow_attested_off", &self.overflow_attested_off)
            .field("signed_in", &self.signed_in)
            .field("quarantined", &self.quarantined)
            .field("disabled", &self.disabled)
            .field("clearance", &self.clearance)
            .field("max_subagent_threads", &self.max_subagent_threads)
            .field("disable_web_search", &self.disable_web_search)
            .field("closed_by_hx", &self.closed_by_hx)
            .field("stop_grace_ms", &self.stop_grace_ms)
            .field("context_limit_tokens", &self.context_limit_tokens)
            .finish()
    }
}

impl Default for CodexAdapterConfig {
    fn default() -> Self {
        Self {
            binary_path: PathBuf::from("codex"),
            pinned_version: DEFAULT_CODEX_VERSION.to_string(),
            pinned_sha256: None,
            doctor_passed_version: None,
            overflow_attested_off: false,
            signed_in: false,
            quarantined: false,
            disabled: false,
            clearance: Clearance::Open,
            max_subagent_threads: DEFAULT_CODEX_MAX_SUBAGENT_THREADS,
            disable_web_search: true,
            closed_by_hx: false,
            env_config: EnvConfig::default(),
            parent_env_override: None,
            extra_args: Vec::new(),
            extra_env: BTreeMap::new(),
            stop_grace_ms: DEFAULT_STOP_GRACE_MS,
            context_limit_tokens: None,
            quota_probe_mode: CodexQuotaProbeMode::AppServer,
            clock: Arc::new(SystemClock),
        }
    }
}

#[derive(Default)]
struct CodexProcessState {
    children: HashMap<u32, Child>,
    /// Slots atomically reserved by in-flight `start`, `resume`, `probe_quota`, or `stop`
    /// operations so concurrent callers can never race past Codex's serial `auth.json` rule (D4).
    pending_slots: usize,
}

struct CodexSlotGuard<'a> {
    state: &'a Mutex<CodexProcessState>,
    released: bool,
}

impl<'a> CodexSlotGuard<'a> {
    fn commit_child(mut self, pid: u32, child: Child) {
        let mut guard = self
            .state
            .lock()
            .expect("codex process state mutex poisoned");
        guard.children.insert(pid, child);
        guard.pending_slots = guard.pending_slots.saturating_sub(1);
        self.released = true;
    }
}

impl Drop for CodexSlotGuard<'_> {
    fn drop(&mut self) {
        if !self.released {
            if let Ok(mut guard) = self.state.lock() {
                guard.pending_slots = guard.pending_slots.saturating_sub(1);
            }
            self.released = true;
        }
    }
}

/// OpenAI Codex CLI adapter (`06-adapters.md` §5).
pub struct CodexAdapter {
    config: Mutex<CodexAdapterConfig>,
    state: Mutex<CodexProcessState>,
    probe_timeout: Mutex<Duration>,
}

impl CodexAdapter {
    pub fn new(config: CodexAdapterConfig) -> Self {
        Self {
            config: Mutex::new(config),
            state: Mutex::new(CodexProcessState::default()),
            probe_timeout: Mutex::new(Duration::from_millis(DEFAULT_PROBE_TIMEOUT_MS)),
        }
    }

    /// Sets the bounded timeout used for `--version`, `app-server`, and subprocess quota probes.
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

    pub fn config_snapshot(&self) -> CodexAdapterConfig {
        self.config.lock().expect("config mutex poisoned").clone()
    }

    pub fn set_quarantined(&self, quarantined: bool) {
        let mut cfg = self.config.lock().expect("config mutex poisoned");
        cfg.quarantined = quarantined;
    }

    pub fn set_disabled(&self, disabled: bool) {
        let mut cfg = self.config.lock().expect("config mutex poisoned");
        cfg.disabled = disabled;
    }

    /// Atomically checks for zero active/pending Codex processes and reserves the single
    /// serial slot under mutex (eliminating TOCTOU races on `auth.json`, D4).
    fn acquire_serial_slot(
        &self,
        on_busy: impl FnOnce() -> AdapterError,
    ) -> Result<CodexSlotGuard<'_>> {
        let mut guard = self
            .state
            .lock()
            .expect("codex process state mutex poisoned");
        guard
            .children
            .retain(|_pid, child| matches!(child.try_wait(), Ok(None)));
        if !guard.children.is_empty() || guard.pending_slots > 0 {
            return Err(on_busy());
        }
        guard.pending_slots += 1;
        Ok(CodexSlotGuard {
            state: &self.state,
            released: false,
        })
    }

    /// Reaps any exited children and returns the number of currently live or reserved Codex slots.
    ///
    /// Used to enforce Codex's serial sign-in rule (`06-adapters.md` §5, D4):
    /// one `auth.json` is never shared across concurrent legs or between a leg and a probe.
    pub fn active_leg_count(&self) -> usize {
        let mut guard = self
            .state
            .lock()
            .expect("codex process state mutex poisoned");
        guard
            .children
            .retain(|_pid, child| matches!(child.try_wait(), Ok(None)));
        guard.children.len() + guard.pending_slots
    }

    /// Builds the exact CLI argument vector for `codex exec --json --sandbox workspace-write ...`.
    ///
    /// Guarantees:
    /// - `--json` and `--sandbox workspace-write` are always passed explicitly; inside hx's own
    ///   wall (`closed_by_hx`) the tool's sandbox is off instead
    /// - Subagent thread cap `-c agents.max_threads=<cap>` (D-12)
    /// - Web search switched off when `disable_web_search` is true (`private` legs, D-13)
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
        args.extend(sandbox_args(cfg)?);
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
        // End-of-options separator ensures briefs starting with `---` or `-` never parse as flags.
        args.push("--".to_string());
        args.push(prompt.to_string());

        ensure_no_forbidden_codex_flags(&args)?;
        Ok(args)
    }

    /// Builds the exact CLI argument vector for `codex exec resume <SESSION_ID> ...` inside one leg.
    pub fn build_resume_args(
        cfg: &CodexAdapterConfig,
        session_id: &str,
        msg: &str,
    ) -> Result<Vec<String>> {
        ensure_no_forbidden_codex_flags(&cfg.extra_args)?;

        let mut args = Vec::new();
        args.extend(cfg.extra_args.iter().cloned());
        args.push("exec".to_string());
        args.push("resume".to_string());
        args.push(session_id.to_string());
        args.push("--json".to_string());
        args.extend(sandbox_args(cfg)?);
        args.push("-c".to_string());
        args.push(format!("agents.max_threads={}", cfg.max_subagent_threads));
        if cfg.disable_web_search {
            args.push("-c".to_string());
            args.push("web_search=\"disabled\"".to_string());
        }
        args.push("--".to_string());
        args.push(msg.to_string());

        ensure_no_forbidden_codex_flags(&args)?;
        Ok(args)
    }

    /// Builds the strict allow-listed environment for a Codex leg (D30).
    pub fn build_leg_env(
        cfg: &CodexAdapterConfig,
        pack_env: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>> {
        let mut builder = AllowListEnvBuilder::from_config(&cfg.env_config);
        builder.extend(pack_env.iter().map(|(k, v)| (k.clone(), v.clone())));
        builder.extend(cfg.extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
        builder.build("codex")
    }

    /// Waits for a spawned Codex child process to exit (up to `timeout`) and updates
    /// `handle.exit_code`, `handle.signal`, and `handle.session` (when `thread.started` appeared).
    pub fn wait_for_exit(&self, handle: &mut SessionHandle, timeout: Duration) -> Result<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            let mut guard = self
                .state
                .lock()
                .expect("codex process state mutex poisoned");
            if let Some(child) = guard.children.get_mut(&handle.pid) {
                if let Some(status) = child.try_wait()? {
                    handle.exit_code = status.code();
                    handle.signal = exit_status_signal(&status);
                    guard.children.remove(&handle.pid);
                    drop(guard);
                    self.hydrate_session_id(handle);
                    return Ok(true);
                }
            } else {
                drop(guard);
                self.hydrate_session_id(handle);
                return Ok(!is_process_group_alive(handle.pgid));
            }
            drop(guard);

            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn hydrate_session_id(&self, handle: &mut SessionHandle) {
        if handle.session.is_none() {
            if let Ok(parsed) = self.events(handle) {
                if let Some(sid) = parsed.session_id {
                    handle.session = Some(sid);
                }
            }
        }
    }

    fn query_binary_version(cfg: &CodexAdapterConfig, timeout: Duration) -> Result<String> {
        let mut builder = AllowListEnvBuilder::from_config(&cfg.env_config);
        builder.extend(cfg.extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
        builder.strip_api_keys();
        let env = builder.build("codex")?;

        let mut cmd = Command::new(&cfg.binary_path);
        cmd.args(&cfg.extra_args)
            .arg("--version")
            .env_clear()
            .envs(env);

        let grace = Duration::from_millis(cfg.stop_grace_ms.min(2_000));
        let output = run_command_with_timeout(&mut cmd, timeout, grace)
            .map_err(|e| AdapterError::SpawnFailed(format!("codex --version failed: {e}")))?;
        if !output.status.success() {
            let err_txt = String::from_utf8_lossy(&output.stderr);
            return Err(AdapterError::SpawnFailed(format!(
                "codex --version exited with {:?}: {}",
                output.status.code(),
                err_txt.trim()
            )));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(extract_version_token(&stdout))
    }

    /// Asks `codex app-server` for the limits: `initialize`, `initialized`, then one
    /// `account/rateLimits/read`. Never starts a thread/turn and never calls
    /// `account/rateLimitResetCredit/consume` (`06-adapters.md` §5.2).
    ///
    /// Drains stderr concurrently with a bounded buffer and enforces `timeout` with process-group
    /// termination so a noisy or hung `app-server` can never deadlock or hang the caller.
    fn probe_via_app_server(
        cfg: &CodexAdapterConfig,
        now: DateTime<Utc>,
        timeout: Duration,
    ) -> Result<Vec<QuotaProbeRow>> {
        ensure_no_forbidden_codex_flags(&cfg.extra_args)?;
        let env = Self::build_leg_env(cfg, &BTreeMap::new())?;

        let mut cmd = Command::new(&cfg.binary_path);
        cmd.args(&cfg.extra_args)
            .arg("app-server")
            .env_clear()
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = spawn_in_process_group(&mut cmd).map_err(|e| {
            AdapterError::ProbeFailed(format!("failed to spawn codex app-server: {e}"))
        })?;
        let pgid = child.id();
        let stop_grace = Duration::from_millis(cfg.stop_grace_ms.min(2_000));

        // Drain stderr concurrently (bounded to 64 KiB capture, draining rest to EOF) so a noisy
        // app-server can never deadlock on a full OS stderr pipe buffer.
        let stderr_pipe = child.stderr.take();
        let stderr_handle = std::thread::spawn(move || {
            stderr_pipe
                .map(|p| read_bounded_to_eof(p, 64 * 1024))
                .unwrap_or_default()
        });

        let stdout_pipe = child.stdout.take();
        let (tx, rx) = mpsc::channel::<Value>();
        let stdout_handle = std::thread::spawn(move || {
            let lines = stdout_pipe.map(|p| BufReader::new(p).lines());
            for line in lines.into_iter().flatten().map_while(|line| line.ok()) {
                if let Ok(message) = serde_json::from_str::<Value>(&line) {
                    // Nobody listens any more once the answer is in; keep draining.
                    let _ = tx.send(message);
                }
            }
        });

        let answer = child
            .stdin
            .take()
            .ok_or_else(|| AdapterError::ProbeFailed("codex app-server has no stdin".to_string()))
            // `stdin` is closed at the end of this call: that is how the server is told to end.
            .and_then(|stdin| ask_for_rate_limits(stdin, &rx, timeout));

        // The server may still have a renewed sign-in to save.
        if answer.is_ok() {
            let deadline = Instant::now() + APP_SERVER_END_WAIT;
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = stop_child_process_group(&mut child, pgid, stop_grace);
        let _ = stdout_handle.join();
        let stderr_bytes = stderr_handle.join().unwrap_or_default();

        let answer = answer.map_err(|e| match String::from_utf8_lossy(&stderr_bytes).trim() {
            "" => e,
            said => AdapterError::ProbeFailed(format!("{e}: {said}")),
        })?;
        let mut rows = parse_codex_rate_limits_response(&answer.to_string(), now)?;
        // Credits are spent when the plan is used up. Goals with a pacer do not know this row.
        if cfg.closed_by_hx && answer["result"]["rateLimits"]["credits"]["hasCredits"] == true {
            rows.push(QuotaProbeRow::paid_usage("codex", now));
        }
        Ok(rows)
    }
}

/// The server refuses every request before the handshake.
fn ask_for_rate_limits(
    mut stdin: ChildStdin,
    answers: &mpsc::Receiver<Value>,
    timeout: Duration,
) -> Result<Value> {
    let deadline = Instant::now() + timeout;
    let mut send = |message: Value| {
        writeln!(stdin, "{message}").map_err(|e| {
            AdapterError::ProbeFailed(format!("failed writing app-server request: {e}"))
        })
    };
    let answer_to = |id: i64| loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match answers.recv_timeout(left) {
            Ok(message) if message.get("id").and_then(Value::as_i64) == Some(id) => {
                return Ok(message);
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(AdapterError::ProbeFailed(format!(
                    "codex app-server timed out after {}ms waiting for rateLimits response",
                    timeout.as_millis()
                )));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(AdapterError::ProbeFailed(
                    "codex app-server returned no rateLimits response".to_string(),
                ));
            }
        }
    };

    let client = json!({"name": "hx", "title": "hx", "version": env!("CARGO_PKG_VERSION")});
    send(
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"clientInfo": client}}),
    )?;
    let hello = answer_to(0)?;
    if let Some(error) = hello.get("error") {
        return Err(AdapterError::ProbeFailed(format!(
            "codex app-server refused initialize: {error}"
        )));
    }
    send(json!({"jsonrpc": "2.0", "method": "initialized"}))?;
    send(json!({"jsonrpc": "2.0", "id": 1, "method": "account/rateLimits/read"}))?;
    answer_to(1)
}

impl Adapter for CodexAdapter {
    fn tool_name(&self) -> &str {
        "codex"
    }

    fn preflight(&self) -> PreflightOutcome {
        let cfg = self.config_snapshot();
        let now = cfg.clock.now();

        if cfg.disabled {
            return PreflightOutcome::refused(
                "codex",
                PreflightRefusalReason::Disabled,
                Some("provider disabled".to_string()),
                now,
            );
        }

        if cfg.quarantined {
            return PreflightOutcome::refused(
                "codex",
                PreflightRefusalReason::Quarantined,
                Some("adapter quarantined until hx doctor passes".to_string()),
                now,
            );
        }

        if let Err(err) = ensure_no_forbidden_codex_flags(&cfg.extra_args) {
            return PreflightOutcome::refused(
                "codex",
                PreflightRefusalReason::BareFlagForbidden,
                Some(err.to_string()),
                now,
            );
        }

        // 1. Binary exists at pinned path.
        if !cfg.binary_path.is_file() {
            return PreflightOutcome::refused(
                "codex",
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
                            "codex",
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
                        "codex",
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
                        "codex",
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
                    "codex",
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
                    "codex",
                    PreflightRefusalReason::DoctorMissing,
                    Some(format!(
                        "no passing hx doctor record for codex {}",
                        cfg.pinned_version
                    )),
                    now,
                );
            }
            Some(ver) if ver != &cfg.pinned_version => {
                return PreflightOutcome::refused(
                    "codex",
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

        // 5. Parent environment API-key check (D30).
        let parent_keys = match &cfg.parent_env_override {
            Some(env_map) => scan_env_for_api_keys(env_map),
            None => scan_process_env_for_api_keys(),
        };
        if !parent_keys.is_empty() {
            return PreflightOutcome::refused(
                "codex",
                PreflightRefusalReason::ApiKeyPresent,
                Some(parent_keys.join(",")),
                now,
            );
        }

        // 6. Second barrier: allow-listed child environment check.
        if let Err(AdapterError::PreflightRefused { reason, detail, .. }) =
            Self::build_leg_env(&cfg, &BTreeMap::new())
        {
            return PreflightOutcome::refused("codex", reason, detail, now);
        }

        // 7. Paid overflow attestation off (D-02).
        if !cfg.overflow_attested_off {
            return PreflightOutcome::refused(
                "codex",
                PreflightRefusalReason::OverflowNotAttested,
                Some("owner attestation that paid overflow is off is missing".to_string()),
                now,
            );
        }

        // 8. Sign-in valid under worker user (D-03).
        if !cfg.signed_in {
            return PreflightOutcome::refused(
                "codex",
                PreflightRefusalReason::NotSignedIn,
                Some("worker user is not signed in to codex plan".to_string()),
                now,
            );
        }

        PreflightOutcome::ok("codex", &cfg.pinned_version, cfg.clearance, now)
    }

    fn probe_quota(&self) -> Result<Vec<QuotaProbeRow>> {
        // Serial sign-in rule (`06-adapters.md` §5, `07-quota.md` §2.2, D4):
        // Atomically reserve the serial slot so no leg or concurrent probe can share `auth.json`.
        let _slot = self.acquire_serial_slot(|| {
            AdapterError::ProbeFailed(
                "cannot probe codex quota while a codex leg or probe is running (serial auth.json rule)"
                    .to_string(),
            )
        })?;

        let cfg = self.config_snapshot();
        let now = cfg.clock.now();
        let timeout = self.probe_timeout();

        match &cfg.quota_probe_mode {
            CodexQuotaProbeMode::None => Ok(Vec::new()),
            CodexQuotaProbeMode::Static(rows) => Ok(rows
                .iter()
                .cloned()
                .map(|mut r| {
                    r.observed_at = now;
                    r
                })
                .collect()),
            CodexQuotaProbeMode::AppServer => Self::probe_via_app_server(&cfg, now, timeout),
            CodexQuotaProbeMode::SubprocessArgs(probe_args) => {
                ensure_no_forbidden_codex_flags(probe_args)?;
                let env = Self::build_leg_env(&cfg, &BTreeMap::new())?;
                let mut cmd = Command::new(&cfg.binary_path);
                cmd.args(&cfg.extra_args)
                    .args(probe_args)
                    .env_clear()
                    .envs(env);
                let grace = Duration::from_millis(cfg.stop_grace_ms.min(2_000));
                let output = run_command_with_timeout(&mut cmd, timeout, grace).map_err(|e| {
                    AdapterError::ProbeFailed(format!("codex quota probe failed: {e}"))
                })?;
                if !output.status.success() {
                    return Err(AdapterError::ProbeFailed(format!(
                        "codex quota probe exited with {:?}: {}",
                        output.status.code(),
                        String::from_utf8_lossy(&output.stderr).trim()
                    )));
                }
                let stdout = String::from_utf8_lossy(&output.stdout);
                parse_quota_probe_json(&stdout, "codex", now)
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

        // Serial sign-in enforcement (D4 / `06-adapters.md` §5):
        // Atomically reserve the sole slot across check + spawn + child registration.
        let slot = self.acquire_serial_slot(|| {
            AdapterError::InvalidConfig(
                "concurrent codex exec leg refused: one auth.json must be used serially (D4)"
                    .to_string(),
            )
        })?;

        let cfg = self.config_snapshot();
        let env = Self::build_leg_env(&cfg, &leg.pack_env)?;

        let brief_path = if leg.brief.is_absolute() {
            leg.brief.clone()
        } else {
            leg.clone.join(&leg.brief)
        };
        let prompt = fs::read_to_string(&brief_path)?;

        let args = Self::build_start_args(&cfg, &prompt, &leg.model)?;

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

        slot.commit_child(pid, child);

        Ok(SessionHandle {
            leg: leg.leg.clone(),
            tool: "codex".to_string(),
            tool_version: cfg.pinned_version,
            pid,
            pgid,
            // Codex assigns its thread/session id inside the `thread.started` stream event.
            session: None,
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
        Ok(parse_codex_stream(
            &stdout_raw,
            &stderr_raw,
            handle.exit_code,
            handle.signal,
            cfg.clock.as_ref(),
        ))
    }

    fn resume(&self, handle: &SessionHandle, msg: &str) -> Result<SessionHandle> {
        let session_id = match handle.session.as_deref().filter(|s| !s.is_empty()) {
            Some(s) => s.to_string(),
            None => {
                // Read session id from the first run's stream (`06-adapters.md` §5).
                self.events(handle)?
                    .session_id
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AdapterError::ResumeFailed(
                            "cannot resume codex leg without thread_id from stream".to_string(),
                        )
                    })?
            }
        };

        let pf = self.preflight();
        if !pf.ok {
            return Err(AdapterError::PreflightRefused {
                tool: pf.tool,
                reason: pf.reason.unwrap_or(PreflightRefusalReason::Disabled),
                detail: pf.detail,
            });
        }

        let slot = self.acquire_serial_slot(|| {
            AdapterError::ResumeFailed(
                "cannot resume codex leg while another codex process is active".to_string(),
            )
        })?;

        let cfg = self.config_snapshot();
        let env = Self::build_leg_env(&cfg, &handle.pack_env)?;
        let args = Self::build_resume_args(&cfg, &session_id, msg)?;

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

        slot.commit_child(pid, child);

        Ok(SessionHandle {
            leg: handle.leg.clone(),
            tool: "codex".to_string(),
            tool_version: cfg.pinned_version,
            pid,
            pgid,
            session: Some(session_id),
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

        // Hold a pending slot while terminating the tracked child so no concurrent start/probe
        // can race in before the process group has actually exited.
        let (tracked_child, _stop_slot) = {
            let mut guard = self
                .state
                .lock()
                .expect("codex process state mutex poisoned");
            if let Some(child) = guard.children.remove(&handle.pid) {
                guard.pending_slots += 1;
                (
                    Some(child),
                    Some(CodexSlotGuard {
                        state: &self.state,
                        released: false,
                    }),
                )
            } else {
                (None, None)
            }
        };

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

/// Exactly one wall: the tool's own sandbox, or hx's around the whole tool.
fn sandbox_args(cfg: &CodexAdapterConfig) -> Result<Vec<String>> {
    let args: &[&str] = if !cfg.closed_by_hx {
        &["--sandbox", "workspace-write"]
    } else if cfg.binary_path == Path::new(SANDBOX_EXEC) {
        &[
            "--dangerously-bypass-approvals-and-sandbox",
            "--skip-git-repo-check",
        ]
    } else {
        return Err(AdapterError::InvalidConfig(
            "codex runs without its own sandbox only inside hx's wall".to_string(),
        ));
    };
    Ok(args.iter().map(|a| a.to_string()).collect())
}

/// Rejects flags that violate `06-adapters.md` §5 or D30 (`--cloud`, `--env`, `--full-auto`, `--trust`, `--bare`).
/// Stops scanning at `--` so positional prompt text after the end-of-options marker is not misread as a flag.
pub fn ensure_no_forbidden_codex_flags(args: &[String]) -> Result<()> {
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "--bare" || arg.starts_with("--bare=") {
            return Err(AdapterError::InvalidConfig(
                "--bare is strictly forbidden by D30".to_string(),
            ));
        }
        if arg == "--cloud" || arg.starts_with("--cloud=") {
            return Err(AdapterError::InvalidConfig(
                "codex --cloud mode is forbidden by 06-adapters.md §5".to_string(),
            ));
        }
        if arg == "--env" || arg.starts_with("--env=") {
            return Err(AdapterError::InvalidConfig(
                "codex --env cloud mode is forbidden by 06-adapters.md §5".to_string(),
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
                "codex --trust is not passed; legs must not load untrusted project configs"
                    .to_string(),
            ));
        }
    }
    Ok(())
}

/// Parses Codex's `codex exec --json` raw stdout + stderr into a normalised stream (`06-adapters.md` §5.1).
///
/// Key classification rules (`EVIDENCE.md` §4.2, `06-adapters.md` §3.1):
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
                    "contextWindowExceeded" => {
                        parsed.context_error = Some(if err_msg.is_empty() {
                            "codexErrorInfo: contextWindowExceeded".to_string()
                        } else {
                            err_msg.to_string()
                        });
                    }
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
                                &mut parsed.refused_error,
                                &mut parsed.context_error,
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
            &mut parsed.refused_error,
            &mut parsed.context_error,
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
/// (`06-adapters.md` §5.2, `EVIDENCE.md` §4.2).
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

    // Case 1: Array of rate-limit buckets (`result.rateLimits` or `result.windows` or root array).
    let maybe_arr = val
        .as_array()
        .or_else(|| val.get("rateLimits").and_then(Value::as_array))
        .or_else(|| val.get("rate_limits").and_then(Value::as_array))
        .or_else(|| val.get("windows").and_then(Value::as_array));

    if let Some(arr) = maybe_arr {
        for item in arr {
            if let Some(row) = extract_single_codex_rate_limit(item, None, now) {
                rows.push(row);
            }
        }
        if !rows.is_empty() {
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
                if let Some(row) = extract_single_codex_rate_limit(sub, Some(key), now) {
                    rows.push(row);
                    found_named = true;
                }
            }
        }
        if !found_named {
            if let Some(row) = extract_single_codex_rate_limit(container, None, now) {
                rows.push(row);
            }
        }
    }

    if rows.is_empty() {
        return Err(AdapterError::ProbeFailed(
            "codex rateLimits response contained no readable windows".to_string(),
        ));
    }

    Ok(rows)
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

/// Maps Codex rate-limit window names to canonical window names (`07-quota.md` §2.1).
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
    refused_error: &mut Option<String>,
    context_error: &mut Option<String>,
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

    // 3. Documented Codex throttle text (`EVIDENCE.md` §4.2, `06-adapters.md` §3.1):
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

    // 4. Documented Codex plan-limit text (`EVIDENCE.md` §4.2, `06-adapters.md` §3.1):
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
        return;
    }

    // 6. Context too large
    if lower.contains("context_length_exceeded")
        || lower.contains("context window exceeded")
        || lower.contains("maximum context length")
        || lower.contains("input exceeds the context window")
        || lower.contains("prompt is too long")
    {
        if context_error.is_none() {
            *context_error = Some(text.to_string());
        }
        return;
    }

    // 7. Safeguard / content policy refusal
    if (lower.contains("usage policy")
        || lower.contains("content_policy")
        || lower.contains("safeguard refusal")
        || lower.contains("safety system")
        || lower.contains("refused by safety")
        || lower.contains("cannot assist with that request due to safety"))
        && refused_error.is_none()
    {
        *refused_error = Some(text.to_string());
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
