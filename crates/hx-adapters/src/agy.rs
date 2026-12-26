//! Antigravity (`agy`) CLI adapter (M2-03, `06-adapters.md` §6, `EVIDENCE.md` §4.3).
//!
//! Implements the seven-operation `Adapter` contract for `agy`:
//! - Spawns `agy -p --output-format stream-json` with Gemini-pool models only (`open` clearance, D36)
//! - Quota probe via `agy usage --json` (Gemini pool only, five-hour + weekly windows, `used = 1 - remaining`)
//! - Always inspects stderr for soft-denied tool calls that exit 0 -> `EndClass::Denied` (NEVER `Ok`, D31)
//! - Short context ceiling (`150_000` input tokens) separating `CONTEXT` from `THROTTLE` on bare 429s with quota left
//! - Default session ceiling = 1; unlocked to 2 ONLY when `AgyIsolationRecord` passes 20/20 trials
//!   for the current pinned version; version bump clears the record and resets ceiling to 1 (M2-04/M2-T04)
//! - Quota jump detection helper for hidden background quota consumption (`06-adapters.md` §6, `07-quota.md` §2.3).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::activity::{about, StepState};
use crate::adapter::{
    allocate_resume_audit_files, classify_pure, exit_status_signal, is_process_group_alive,
    needs_quota_probe, run_command_with_timeout, spawn_in_process_group, stop_child_process_group,
    stop_process_group, Adapter, ClassifyContext, ClassifyInput, DEFAULT_PROBE_TIMEOUT_MS,
};
use crate::agy_isolation::AgyIsolationRecord;
use crate::claude::{
    extract_version_token, parse_quota_probe_json, parse_relative_duration, parse_timestamp_value,
    DEFAULT_STOP_GRACE_MS,
};
use crate::clock::{Clock, SystemClock};
use crate::env::{
    scan_env_for_api_keys, scan_process_env_for_api_keys, AllowListEnvBuilder, EnvConfig,
};
use crate::error::{AdapterError, Result};
use crate::quota::{AdapterAlert, JUMP_ALERT_MEDIAN_MULTIPLIER};
use crate::types::{
    Clearance, EndClass, LegStartSpec, LimitWhat, NormalEvent, NormalEventKind, ParsedStream,
    PreflightOutcome, PreflightRefusalReason, QuotaProbeRow, SessionHandle, StopReason,
    TokenCounts, ToolPhase,
};

/// Default pinned Antigravity CLI version (`06-adapters.md` §6, `EVIDENCE.md` §4.3).
pub const DEFAULT_AGY_VERSION: &str = "1.6.3";

/// Short context input-token ceiling for `agy` (`06-adapters.md` §6: 150k tokens).
/// Headless sessions reaching ~180k-240k input tokens were rejected with bare 429s while quota remained.
pub const DEFAULT_AGY_CONTEXT_LIMIT_TOKENS: u64 = 150_000;

/// Default session ceiling for `agy` before D-11 / M2-T04 passes (`06-adapters.md` §6).
pub const DEFAULT_AGY_SESSION_CEILING: u32 = 1;

/// Maximum session ceiling for `agy` once two-process isolation passes 20/20 for the pinned version.
pub const UNLOCKED_AGY_SESSION_CEILING: u32 = 2;

/// How `AgyAdapter::probe_quota()` reads Antigravity usage (`06-adapters.md` §6.2).
#[derive(Debug, Clone)]
pub enum AgyQuotaProbeMode {
    /// Runs `<binary> [extra_args...] usage --json` and parses Gemini-pool buckets.
    AgyUsageJson,
    /// Runs `<binary> [extra_args...] <probe_args...>` and parses either `agy usage --json`
    /// or generic quota probe rows.
    SubprocessArgs(Vec<String>),
    /// Returns static readings (for pure unit tests).
    Static(Vec<QuotaProbeRow>),
    /// No external probe source configured.
    None,
}

/// Configuration for `AgyAdapter` (`06-adapters.md` §6).
#[derive(Clone)]
pub struct AgyAdapterConfig {
    /// Path to the pinned `agy` binary (or `hx-stub` in tests).
    pub binary_path: PathBuf,
    /// Pinned semantic version expected from `<binary> --version` (e.g. `"1.6.3"`).
    pub pinned_version: String,
    /// Optional expected lowercase SHA-256 hex digest of the binary (`06-adapters.md` §8).
    pub pinned_sha256: Option<String>,
    /// Version for which `hx doctor` passed (`None` -> `DoctorMissing`).
    pub doctor_passed_version: Option<String>,
    /// Owner attestation that paid overages are switched off (D-02).
    pub overflow_attested_off: bool,
    /// Whether the worker sign-in works under the worker OS user (D-03).
    pub signed_in: bool,
    /// Adapter quarantine flag (set on version drift or `DENIED`).
    pub quarantined: bool,
    /// Provider disabled flag (set on `AUTH` or by owner).
    pub disabled: bool,
    /// Highest confidentiality class cleared for Google/Antigravity (`Open` only per D36).
    pub clearance: Clearance,
    /// D-11: pass `--no-server` to run with an embedded language server instead of a shared one.
    pub use_no_server: bool,
    /// Only used if worker settings allow-list cannot run builds (`06-adapters.md` §6). Default false.
    pub dangerously_skip_permissions: bool,
    /// Optional `--effort` value.
    pub effort: Option<String>,
    /// Optional `--print-timeout` value (e.g. `"15m"`).
    pub print_timeout: Option<String>,
    /// Input-token ceiling separating `CONTEXT` from `THROTTLE` on bare 429 with quota left (150k).
    pub context_limit_tokens: u64,
    /// Recorded M2-T04 two-process isolation test result. Unlocks ceiling=2 ONLY when
    /// `passed == true` AND `tool_version == pinned_version`.
    pub isolation_record: Option<AgyIsolationRecord>,
    /// Base allow-listed environment configuration (`06-adapters.md` §2.8).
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
    /// Quota probe source (`agy usage --json`).
    pub quota_probe_mode: AgyQuotaProbeMode,
    /// Harness clock (never vendor-printed timestamps).
    pub clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for AgyAdapterConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgyAdapterConfig")
            .field("binary_path", &self.binary_path)
            .field("pinned_version", &self.pinned_version)
            .field("pinned_sha256", &self.pinned_sha256)
            .field("doctor_passed_version", &self.doctor_passed_version)
            .field("overflow_attested_off", &self.overflow_attested_off)
            .field("signed_in", &self.signed_in)
            .field("quarantined", &self.quarantined)
            .field("disabled", &self.disabled)
            .field("clearance", &self.clearance)
            .field("use_no_server", &self.use_no_server)
            .field(
                "dangerously_skip_permissions",
                &self.dangerously_skip_permissions,
            )
            .field("context_limit_tokens", &self.context_limit_tokens)
            .field(
                "isolation_passed",
                &self.isolation_record.as_ref().map(|r| r.passed),
            )
            .finish()
    }
}

impl Default for AgyAdapterConfig {
    fn default() -> Self {
        Self {
            binary_path: PathBuf::from("agy"),
            pinned_version: DEFAULT_AGY_VERSION.to_string(),
            pinned_sha256: None,
            doctor_passed_version: None,
            overflow_attested_off: false,
            signed_in: false,
            quarantined: false,
            disabled: false,
            clearance: Clearance::Open,
            use_no_server: true,
            dangerously_skip_permissions: false,
            effort: None,
            print_timeout: Some("15m".to_string()),
            context_limit_tokens: DEFAULT_AGY_CONTEXT_LIMIT_TOKENS,
            isolation_record: None,
            env_config: EnvConfig::default(),
            parent_env_override: None,
            extra_args: Vec::new(),
            extra_env: BTreeMap::new(),
            stop_grace_ms: DEFAULT_STOP_GRACE_MS,
            quota_probe_mode: AgyQuotaProbeMode::AgyUsageJson,
            clock: Arc::new(SystemClock),
        }
    }
}

#[derive(Default)]
struct AgyProcessState {
    children: HashMap<u32, Child>,
    /// Leg slots reserved during `start`, `resume`, or `stop` to eliminate TOCTOU races
    /// against `effective_session_ceiling()` (M2-T04).
    pending_slots: usize,
    /// In-flight `probe_quota` calls (serialized against legs when ceiling <= 1).
    active_probes: usize,
}

struct AgyLegSlotGuard<'a> {
    state: &'a Mutex<AgyProcessState>,
    released: bool,
}

impl<'a> AgyLegSlotGuard<'a> {
    fn commit_child(mut self, pid: u32, child: Child) {
        let mut guard = self.state.lock().expect("agy process state mutex poisoned");
        guard.children.insert(pid, child);
        guard.pending_slots = guard.pending_slots.saturating_sub(1);
        self.released = true;
    }
}

impl Drop for AgyLegSlotGuard<'_> {
    fn drop(&mut self) {
        if !self.released {
            if let Ok(mut guard) = self.state.lock() {
                guard.pending_slots = guard.pending_slots.saturating_sub(1);
            }
            self.released = true;
        }
    }
}

struct AgyProbeSlotGuard<'a> {
    state: &'a Mutex<AgyProcessState>,
}

impl Drop for AgyProbeSlotGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.active_probes = guard.active_probes.saturating_sub(1);
        }
    }
}

/// Antigravity (`agy`) CLI adapter (`06-adapters.md` §6).
pub struct AgyAdapter {
    config: Mutex<AgyAdapterConfig>,
    state: Mutex<AgyProcessState>,
    probe_timeout: Mutex<Duration>,
}

impl AgyAdapter {
    pub fn new(config: AgyAdapterConfig) -> Self {
        Self {
            config: Mutex::new(config),
            state: Mutex::new(AgyProcessState::default()),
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

    pub fn config_snapshot(&self) -> AgyAdapterConfig {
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

    /// Returns the effective session ceiling for the current pinned version (`06-adapters.md` §6, M2-04):
    /// - `2` ONLY when an `AgyIsolationRecord` passed 20/20 trials for `cfg.pinned_version`
    /// - `1` in all other cases (missing record, failed trial, or different version).
    pub fn effective_session_ceiling(&self) -> u32 {
        let cfg = self.config.lock().expect("config mutex poisoned");
        match &cfg.isolation_record {
            Some(rec) => rec.ceiling_for_version(&cfg.pinned_version),
            None => DEFAULT_AGY_SESSION_CEILING,
        }
    }

    /// Stores an M2-T04 isolation test record and returns the resulting effective ceiling (1 or 2).
    pub fn apply_isolation_record(&self, record: AgyIsolationRecord) -> u32 {
        let mut cfg = self.config.lock().expect("config mutex poisoned");
        let ceiling = record.ceiling_for_version(&cfg.pinned_version);
        cfg.isolation_record = Some(record);
        ceiling
    }

    /// Updates the pinned `agy` version (e.g. after an upgrade).
    ///
    /// Per M2-04 & `06-adapters.md` §6 & §8:
    /// - Clears any isolation record that does not match the new version, resetting ceiling to `1`
    /// - Places the adapter in quarantine until `hx doctor` passes for the new version.
    pub fn update_pinned_version(&self, new_version: impl Into<String>) -> u32 {
        let new_ver = new_version.into();
        let mut cfg = self.config.lock().expect("config mutex poisoned");
        if cfg.pinned_version != new_ver {
            cfg.pinned_version = new_ver.clone();
            if cfg
                .isolation_record
                .as_ref()
                .is_some_and(|r| r.tool_version != new_ver)
            {
                cfg.isolation_record = None;
            }
            cfg.quarantined = true;
        }
        match &cfg.isolation_record {
            Some(rec) => rec.ceiling_for_version(&cfg.pinned_version),
            None => DEFAULT_AGY_SESSION_CEILING,
        }
    }

    /// Atomically checks M2-T04 session ceiling and reserves a leg slot under mutex.
    fn acquire_leg_slot(
        &self,
        on_full: impl FnOnce(usize, usize) -> AdapterError,
    ) -> Result<AgyLegSlotGuard<'_>> {
        // Read ceiling BEFORE locking `self.state` to maintain consistent lock order.
        let ceiling = self.effective_session_ceiling() as usize;
        let mut guard = self.state.lock().expect("agy process state mutex poisoned");
        guard
            .children
            .retain(|_pid, child| matches!(child.try_wait(), Ok(None)));
        let occupied = guard.children.len()
            + guard.pending_slots
            + if ceiling <= 1 { guard.active_probes } else { 0 };
        if occupied >= ceiling {
            return Err(on_full(occupied, ceiling));
        }
        guard.pending_slots += 1;
        Ok(AgyLegSlotGuard {
            state: &self.state,
            released: false,
        })
    }

    /// Atomically reserves a quota-probe slot, serializing against legs & other probes
    /// whenever the M2-T04 session ceiling is 1.
    fn acquire_probe_slot(&self) -> Result<AgyProbeSlotGuard<'_>> {
        let ceiling = self.effective_session_ceiling() as usize;
        let mut guard = self.state.lock().expect("agy process state mutex poisoned");
        guard
            .children
            .retain(|_pid, child| matches!(child.try_wait(), Ok(None)));
        if ceiling <= 1 && (guard.children.len() + guard.pending_slots + guard.active_probes) > 0 {
            return Err(AdapterError::ProbeFailed(
                "cannot probe agy quota while a leg or probe is running at session ceiling 1"
                    .to_string(),
            ));
        }
        guard.active_probes += 1;
        Ok(AgyProbeSlotGuard { state: &self.state })
    }

    /// Reaps exited children and returns the number of currently live or reserved `agy` legs.
    pub fn active_leg_count(&self) -> usize {
        let mut guard = self.state.lock().expect("agy process state mutex poisoned");
        guard
            .children
            .retain(|_pid, child| matches!(child.try_wait(), Ok(None)));
        guard.children.len() + guard.pending_slots
    }

    /// Builds the exact CLI argument vector for `agy -p <prompt> --output-format stream-json ...`.
    ///
    /// Enforces:
    /// - Gemini-pool models only (`is_gemini_pool_model`)
    /// - Never `acp` or `--bare`
    /// - Optional `--no-server` (D-11), `--effort`, `--print-timeout`, `--dangerously-skip-permissions`.
    pub fn build_start_args(
        cfg: &AgyAdapterConfig,
        prompt: &str,
        model: &str,
    ) -> Result<Vec<String>> {
        ensure_no_forbidden_agy_flags(&cfg.extra_args)?;
        if !model.is_empty() && !is_gemini_pool_model(model) {
            return Err(AdapterError::InvalidConfig(format!(
                "agy only allows Gemini-pool models (06-adapters.md §6); refused model '{model}'"
            )));
        }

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

    /// Builds the exact CLI argument vector for `agy -p <msg> --conversation <id> --output-format stream-json`.
    pub fn build_resume_args(
        cfg: &AgyAdapterConfig,
        conversation_id: &str,
        msg: &str,
    ) -> Result<Vec<String>> {
        ensure_no_forbidden_agy_flags(&cfg.extra_args)?;

        let mut args = Vec::new();
        args.extend(cfg.extra_args.iter().cloned());
        args.push("-p".to_string());
        args.push(msg.to_string());
        args.push("--conversation".to_string());
        args.push(conversation_id.to_string());
        args.push("--output-format".to_string());
        args.push("stream-json".to_string());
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

    /// Builds the strict allow-listed environment for an `agy` leg (D30).
    pub fn build_leg_env(
        cfg: &AgyAdapterConfig,
        pack_env: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>> {
        let mut builder = AllowListEnvBuilder::from_config(&cfg.env_config);
        builder.extend(pack_env.iter().map(|(k, v)| (k.clone(), v.clone())));
        builder.extend(cfg.extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
        builder.build("agy")
    }

    /// Waits for a spawned `agy` child process to exit (up to `timeout`) and updates
    /// `handle.exit_code`, `handle.signal`, and `handle.session`.
    pub fn wait_for_exit(&self, handle: &mut SessionHandle, timeout: Duration) -> Result<bool> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let mut guard = self.state.lock().expect("agy process state mutex poisoned");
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

            if std::time::Instant::now() >= deadline {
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

    fn query_binary_version(cfg: &AgyAdapterConfig, timeout: Duration) -> Result<String> {
        let mut builder = AllowListEnvBuilder::from_config(&cfg.env_config);
        builder.extend(cfg.extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
        builder.strip_api_keys();
        let env = builder.build("agy")?;

        let mut cmd = Command::new(&cfg.binary_path);
        cmd.args(&cfg.extra_args)
            .arg("--version")
            .env_clear()
            .envs(env);

        let grace = Duration::from_millis(cfg.stop_grace_ms.min(2_000));
        let output = run_command_with_timeout(&mut cmd, timeout, grace)
            .map_err(|e| AdapterError::SpawnFailed(format!("agy --version failed: {e}")))?;
        if !output.status.success() {
            let err_txt = String::from_utf8_lossy(&output.stderr);
            return Err(AdapterError::SpawnFailed(format!(
                "agy --version exited with {:?}: {}",
                output.status.code(),
                err_txt.trim()
            )));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(extract_version_token(&stdout))
    }
}

impl Adapter for AgyAdapter {
    fn tool_name(&self) -> &str {
        "agy"
    }

    fn preflight(&self) -> PreflightOutcome {
        let cfg = self.config_snapshot();
        let now = cfg.clock.now();

        if cfg.disabled {
            return PreflightOutcome::refused(
                "agy",
                PreflightRefusalReason::Disabled,
                Some("provider disabled".to_string()),
                now,
            );
        }

        if cfg.quarantined {
            return PreflightOutcome::refused(
                "agy",
                PreflightRefusalReason::Quarantined,
                Some("adapter quarantined until hx doctor passes".to_string()),
                now,
            );
        }

        if let Err(err) = ensure_no_forbidden_agy_flags(&cfg.extra_args) {
            return PreflightOutcome::refused(
                "agy",
                PreflightRefusalReason::BareFlagForbidden,
                Some(err.to_string()),
                now,
            );
        }

        // 1. Binary exists at pinned path.
        if !cfg.binary_path.is_file() {
            return PreflightOutcome::refused(
                "agy",
                PreflightRefusalReason::BinaryMissing,
                Some(format!("binary not found at {}", cfg.binary_path.display())),
                now,
            );
        }

        // 2. Binary SHA-256 check (if pinned) — mismatch clears isolation record & quarantines!
        if let Some(expected_sha) = &cfg.pinned_sha256 {
            match fs::read(&cfg.binary_path) {
                Ok(bytes) => {
                    let actual_sha = hx_core::sha256_hex(&bytes);
                    if !actual_sha.eq_ignore_ascii_case(expected_sha) {
                        {
                            let mut guard = self.config.lock().expect("config mutex poisoned");
                            guard.isolation_record = None;
                            guard.quarantined = true;
                        }
                        return PreflightOutcome::refused(
                            "agy",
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
                        "agy",
                        PreflightRefusalReason::BinaryMissing,
                        Some(format!("failed reading binary: {e}")),
                        now,
                    );
                }
            }
        }

        // 3. `--version` equals pinned version (mismatch resets isolation ceiling & quarantines!).
        match Self::query_binary_version(&cfg, self.probe_timeout()) {
            Ok(actual_version) => {
                if actual_version != cfg.pinned_version {
                    {
                        let mut guard = self.config.lock().expect("config mutex poisoned");
                        guard.isolation_record = None;
                        guard.quarantined = true;
                    }
                    return PreflightOutcome::refused(
                        "agy",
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
                    "agy",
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
                    "agy",
                    PreflightRefusalReason::DoctorMissing,
                    Some(format!(
                        "no passing hx doctor record for agy {}",
                        cfg.pinned_version
                    )),
                    now,
                );
            }
            Some(ver) if ver != &cfg.pinned_version => {
                return PreflightOutcome::refused(
                    "agy",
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
                "agy",
                PreflightRefusalReason::ApiKeyPresent,
                Some(parent_keys.join(",")),
                now,
            );
        }

        // 6. Second barrier: allow-listed child environment check.
        if let Err(AdapterError::PreflightRefused { reason, detail, .. }) =
            Self::build_leg_env(&cfg, &BTreeMap::new())
        {
            return PreflightOutcome::refused("agy", reason, detail, now);
        }

        // 7. Paid overflow attestation off (D-02).
        if !cfg.overflow_attested_off {
            return PreflightOutcome::refused(
                "agy",
                PreflightRefusalReason::OverflowNotAttested,
                Some("owner attestation that paid overflow is off is missing".to_string()),
                now,
            );
        }

        // 8. Sign-in valid under worker user (D-03).
        if !cfg.signed_in {
            return PreflightOutcome::refused(
                "agy",
                PreflightRefusalReason::NotSignedIn,
                Some("worker user is not signed in to agy plan".to_string()),
                now,
            );
        }

        PreflightOutcome::ok("agy", &cfg.pinned_version, cfg.clearance, now)
    }

    fn probe_quota(&self) -> Result<Vec<QuotaProbeRow>> {
        // Until M2-T04 unlocks ceiling=2, probe_quota runs strictly between legs (`06-adapters.md` §6).
        let _probe_slot = self.acquire_probe_slot()?;

        let cfg = self.config_snapshot();
        let now = cfg.clock.now();
        let timeout = self.probe_timeout();
        let grace = Duration::from_millis(cfg.stop_grace_ms.min(2_000));

        match &cfg.quota_probe_mode {
            AgyQuotaProbeMode::None => Ok(Vec::new()),
            AgyQuotaProbeMode::Static(rows) => Ok(rows
                .iter()
                .cloned()
                .map(|mut r| {
                    r.observed_at = now;
                    r
                })
                .collect()),
            AgyQuotaProbeMode::AgyUsageJson => {
                let env = Self::build_leg_env(&cfg, &BTreeMap::new())?;
                let mut cmd = Command::new(&cfg.binary_path);
                cmd.args(&cfg.extra_args)
                    .arg("usage")
                    .arg("--json")
                    .env_clear()
                    .envs(env);
                let output = run_command_with_timeout(&mut cmd, timeout, grace).map_err(|e| {
                    AdapterError::ProbeFailed(format!("agy usage --json failed: {e}"))
                })?;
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
            AgyQuotaProbeMode::SubprocessArgs(probe_args) => {
                ensure_no_forbidden_agy_flags(probe_args)?;
                let env = Self::build_leg_env(&cfg, &BTreeMap::new())?;
                let mut cmd = Command::new(&cfg.binary_path);
                cmd.args(&cfg.extra_args)
                    .args(probe_args)
                    .env_clear()
                    .envs(env);
                let output = run_command_with_timeout(&mut cmd, timeout, grace).map_err(|e| {
                    AdapterError::ProbeFailed(format!("agy quota probe failed: {e}"))
                })?;
                if !output.status.success() {
                    return Err(AdapterError::ProbeFailed(format!(
                        "agy quota probe exited with {:?}: {}",
                        output.status.code(),
                        String::from_utf8_lossy(&output.stderr).trim()
                    )));
                }
                let stdout = String::from_utf8_lossy(&output.stdout);
                parse_agy_usage_json(&stdout, now)
                    .or_else(|_| parse_quota_probe_json(&stdout, "agy", now))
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

        // Enforce M2-T04 session ceiling atomically across check + spawn + registration.
        let slot = self.acquire_leg_slot(|active, ceiling| {
            AdapterError::InvalidConfig(format!(
                "agy session ceiling reached ({active}/{ceiling}); concurrent agy leg refused (M2-T04)"
            ))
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
            tool: "agy".to_string(),
            tool_version: cfg.pinned_version,
            pid,
            pgid,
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
        Ok(parse_agy_stream(
            &stdout_raw,
            &stderr_raw,
            handle.exit_code,
            handle.signal,
            cfg.clock.as_ref(),
        ))
    }

    fn resume(&self, handle: &SessionHandle, msg: &str) -> Result<SessionHandle> {
        let conversation_id = match handle.session.as_deref().filter(|s| !s.is_empty()) {
            Some(s) => s.to_string(),
            None => self
                .events(handle)?
                .session_id
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AdapterError::ResumeFailed(
                        "cannot resume agy leg without conversation id".to_string(),
                    )
                })?,
        };

        let pf = self.preflight();
        if !pf.ok {
            return Err(AdapterError::PreflightRefused {
                tool: pf.tool,
                reason: pf.reason.unwrap_or(PreflightRefusalReason::Disabled),
                detail: pf.detail,
            });
        }

        let slot = self.acquire_leg_slot(|_active, ceiling| {
            AdapterError::ResumeFailed(format!(
                "agy session ceiling reached ({ceiling}) during resume"
            ))
        })?;

        let cfg = self.config_snapshot();
        let env = Self::build_leg_env(&cfg, &handle.pack_env)?;
        let args = Self::build_resume_args(&cfg, &conversation_id, msg)?;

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
            tool: "agy".to_string(),
            tool_version: cfg.pinned_version,
            pid,
            pgid,
            session: Some(conversation_id),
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

        // Hold a pending slot while terminating the tracked child so concurrent callers cannot
        // exceed M2-T04 session ceiling before the process group exits.
        let (tracked_child, _stop_slot) = {
            let mut guard = self.state.lock().expect("agy process state mutex poisoned");
            if let Some(child) = guard.children.remove(&handle.pid) {
                guard.pending_slots += 1;
                (
                    Some(child),
                    Some(AgyLegSlotGuard {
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

        // `06-adapters.md` §6 PROPOSED: on resume, compare the conversation id in the new stream
        // with the one requested. A mismatch is `ERROR` (never trusted as a valid continuation).
        if let (Some(expected_id), Some(actual_id)) = (&handle.session, &parsed.session_id) {
            if expected_id != actual_id {
                return Ok(EndClass::Error);
            }
        }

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
            context_limit_tokens: Some(cfg.context_limit_tokens),
        };
        Ok(classify_pure(&input))
    }
}

/// Returns `true` if `model` belongs to Google's Gemini pool (`06-adapters.md` §6).
/// Other vendors' models inside `agy` sit on a separate fixed limit and are never selected.
pub fn is_gemini_pool_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    if lower.contains("claude")
        || lower.contains("opus")
        || lower.contains("sonnet")
        || lower.contains("haiku")
        || lower.contains("anthropic")
        || lower.contains("gpt")
        || lower.contains("openai")
        || lower.contains("codex")
    {
        return false;
    }
    lower.starts_with("gemini")
}

/// Rejects flags forbidden for `agy` (`acp`, `--bare`, pilot/telemetry flags).
pub fn ensure_no_forbidden_agy_flags(args: &[String]) -> Result<()> {
    for arg in args {
        if arg == "--bare" || arg.starts_with("--bare=") {
            return Err(AdapterError::InvalidConfig(
                "--bare is strictly forbidden by D30".to_string(),
            ));
        }
        if arg == "acp" {
            return Err(AdapterError::InvalidConfig(
                "agy acp is not used by hx (06-adapters.md §6)".to_string(),
            ));
        }
        if arg == "--enable-telemetry" || arg == "--telemetry" {
            return Err(AdapterError::InvalidConfig(
                "enabling telemetry is forbidden by 06-adapters.md §6".to_string(),
            ));
        }
    }
    Ok(())
}

/// Verifies that a resumed `agy` stream answered on the exact conversation ID requested
/// (`06-adapters.md` §6 PROPOSED).
pub fn verify_resumed_conversation_id(requested_id: &str, parsed: &ParsedStream) -> Result<()> {
    if let Some(actual) = &parsed.session_id {
        if actual != requested_id {
            return Err(AdapterError::ResumeFailed(format!(
                "agy conversation id mismatch on resume: requested '{requested_id}', got '{actual}'"
            )));
        }
    }
    Ok(())
}

/// Returns `true` if the leg's cumulative input tokens exceed `agy`'s short context ceiling
/// (default `150_000`, `06-adapters.md` §6).
pub fn exceeds_agy_context_ceiling(parsed: &ParsedStream, ceiling_tokens: u64) -> bool {
    parsed.effective_input_tokens() > ceiling_tokens
}

/// Detects an anomalous quota jump on a leg relative to historical points for `(provider, kind)`
/// (`06-adapters.md` §6: hidden background safety pre-check quota drain; `07-quota.md` §2.3: > 3x median).
pub fn detect_quota_jump(
    provider: &str,
    kind: &str,
    leg_points: f64,
    historical_kind_points: &[f64],
    multiplier: f64,
) -> Option<AdapterAlert> {
    if historical_kind_points.is_empty() || leg_points <= 0.0 || multiplier <= 0.0 {
        return None;
    }
    let mut sorted = historical_kind_points.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    let median = if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    };
    if median > 0.0 && leg_points > median * multiplier {
        Some(AdapterAlert {
            code: "quota_jump_detected".to_string(),
            message: format!(
                "provider={provider} kind={kind} spent {leg_points:.2} quota points (> {multiplier:.1}x median {median:.2})"
            ),
        })
    } else {
        None
    }
}

/// Default jump detector using `JUMP_ALERT_MEDIAN_MULTIPLIER` (3.0x median, `07-quota.md` §2.3).
pub fn detect_agy_quota_jump(
    kind: &str,
    leg_points: f64,
    historical_kind_points: &[f64],
) -> Option<AdapterAlert> {
    detect_quota_jump(
        "agy",
        kind,
        leg_points,
        historical_kind_points,
        JUMP_ALERT_MEDIAN_MULTIPLIER,
    )
}

/// Parses `agy usage --json` output (`command.data.groups[].buckets[]`) into `QuotaProbeRow`s
/// (`06-adapters.md` §6.2, `EVIDENCE.md` §4.3).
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

/// Explicit Gemini pool allow-list (`06-adapters.md` §6.2):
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

/// Maps Antigravity bucket IDs to canonical window names (`07-quota.md` §2.1).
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
/// normalised stream (`06-adapters.md` §6.1, `EVIDENCE.md` §4.3).
///
/// Key classification rules:
/// - Always inspects stderr for soft-denied tool notices (even with exit 0 and `status: "SUCCESS"`)
///   -> `NormalEventKind::Tool { denied: true, .. }` -> `EndClass::Denied` (NEVER `Ok`, D31).
/// - `"Individual quota reached. ... Resets in 81h51m32s."` -> `LimitWhat::Quota` with computed `resets_at`.
/// - Bare `"RESOURCE_EXHAUSTED (code 429)"` -> `LimitWhat::Unknown` (so `classify_pure` resolves
///   `QUOTA` vs `CONTEXT` vs `THROTTLE` using `probe_quota()` and the 150k input-token ceiling).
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
                                    &mut parsed.refused_error,
                                    &mut parsed.context_error,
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
                        &mut parsed.refused_error,
                        &mut parsed.context_error,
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
                                &mut parsed.refused_error,
                                &mut parsed.context_error,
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
            &mut parsed.refused_error,
            &mut parsed.context_error,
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

/// Detects Antigravity soft-denial notices printed to stderr (`06-adapters.md` §6, `EVIDENCE.md` §4.3).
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
    refused_error: &mut Option<String>,
    context_error: &mut Option<String>,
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

    // 2. Documented Antigravity quota limit text (`06-adapters.md` §3.1, §6.1, `EVIDENCE.md` §4.3):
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

    // 3. Bare `RESOURCE_EXHAUSTED (code 429)` -> LimitWhat::Unknown so `classify_pure`
    //    resolves QUOTA vs CONTEXT (>150k input tokens) vs THROTTLE using `probe_quota()`!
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
        return;
    }

    // 4. Explicit context-too-large
    if lower.contains("context_length_exceeded")
        || lower.contains("context window exceeded")
        || lower.contains("input token count exceeds")
        || lower.contains("prompt is too long")
    {
        if context_error.is_none() {
            *context_error = Some(text.to_string());
        }
        return;
    }

    // 5. Safeguard / safety refusal
    if ((lower.contains("safety") && lower.contains("refus"))
        || lower.contains("safeguard refusal")
        || lower.contains("content_policy")
        || lower.contains("usage policy")
        || lower.contains("blocked by safety filters")
        || lower.contains("finish_reason: safety"))
        && refused_error.is_none()
    {
        *refused_error = Some(text.to_string());
    }
}

/// Parses `"Resets in 81h51m32s."` from Antigravity's `"Individual quota reached."` text
/// and computes `now + duration` on the harness clock (`06-adapters.md` §6.1).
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
