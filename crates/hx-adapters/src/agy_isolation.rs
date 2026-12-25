//! Two-process concurrent isolation test harness for Antigravity (`agy`) (M2-04 / M2-T04,
//! `06-adapters.md` §6 & §6.3, `EVIDENCE.md` §4.3).
//!
//! Runs 20 concurrent trials of two `agy` processes with distinct markers, using the setting
//! found in D-11 (e.g. `--no-server`):
//! - If 20/20 trials show zero marker cross-talk and zero shared conversation IDs, records a
//!   passing `AgyIsolationRecord` pinned to `tool_version`, unlocking `session_ceiling = 2`.
//! - If ANY trial fails (cross-talk, shared conversation ID, missing marker, timeout, or error),
//!   `resulting_ceiling` stays `1` and `AgyAdapter` refuses a second concurrent leg.
//! - When `tool_version` changes, the old record no longer matches and ceiling resets to `1`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::adapter::{exit_status_signal, spawn_in_process_group, stop_child_process_group};
use crate::agy::{
    ensure_no_forbidden_agy_flags, parse_agy_stream, DEFAULT_AGY_SESSION_CEILING,
    DEFAULT_AGY_VERSION, UNLOCKED_AGY_SESSION_CEILING,
};
use crate::clock::{Clock, SystemClock};
use crate::env::{AllowListEnvBuilder, EnvConfig};
use crate::error::{AdapterError, Result};
use crate::types::NormalEventKind;

/// Required trial count for M2-T04 (`06-adapters.md` §6, `M2.md` M2-T04: 20 of 20 trials).
pub const DEFAULT_AGY_ISOLATION_TRIALS: usize = 20;

/// Per-trial outcome of the concurrent two-process `agy` isolation check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyIsolationTrialResult {
    pub trial: usize,
    pub marker_a: String,
    pub marker_b: String,
    pub conversation_id_a: Option<String>,
    pub conversation_id_b: Option<String>,
    pub a_saw_marker_a: bool,
    pub b_saw_marker_b: bool,
    pub cross_talk_a_saw_b: bool,
    pub cross_talk_b_saw_a: bool,
    pub shared_conversation_id: bool,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
}

/// Persisted M2-T04 result pinned to a specific `agy` version (`M2.md` M2-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyIsolationRecord {
    pub v: u32,
    pub tool: String,
    pub tool_version: String,
    pub use_no_server: bool,
    pub trials_run: usize,
    pub trials_passed: usize,
    pub passed: bool,
    pub resulting_ceiling: u32,
    pub checked_at: DateTime<Utc>,
    pub trials: Vec<AgyIsolationTrialResult>,
}

impl AgyIsolationRecord {
    /// Returns `2` ONLY when all 20/20 trials passed for `current_version`; otherwise `1`.
    /// A version change immediately invalidates the old pass and resets the ceiling to `1`.
    pub fn ceiling_for_version(&self, current_version: &str) -> u32 {
        if self.passed
            && self.tool_version == current_version
            && self.trials_run >= DEFAULT_AGY_ISOLATION_TRIALS
            && self.trials_passed == self.trials_run
        {
            UNLOCKED_AGY_SESSION_CEILING
        } else {
            DEFAULT_AGY_SESSION_CEILING
        }
    }

    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn load_from_path(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)?;
        let rec: Self = serde_json::from_str(&raw)?;
        Ok(rec)
    }
}

/// Configuration for running `run_agy_two_process_test()` (M2-04 / M2-T04).
#[derive(Clone)]
pub struct AgyIsolationConfig {
    /// Path to `agy` (or `hx-stub` in automated tests).
    pub binary_path: PathBuf,
    /// Pinned version of `agy` being verified (e.g. `"1.6.3"`).
    pub pinned_version: String,
    /// D-11 flag: pass `--no-server` to run with an embedded language server.
    pub use_no_server: bool,
    /// Optional Gemini-pool model slug.
    pub model: Option<String>,
    /// Number of concurrent trials to execute (M2-T04 requires 20).
    pub trials: usize,
    /// Allow-listed environment configuration (D30).
    pub env_config: EnvConfig,
    /// Extra CLI args (e.g. `--scenario <path>` when running `hx-stub`).
    pub extra_args: Vec<String>,
    /// Extra environment variables (still checked against API-key guard).
    pub extra_env: BTreeMap<String, String>,
    /// Maximum wall time to wait for each trial's pair of processes.
    pub per_trial_timeout: Duration,
    /// Grace window for stopping timed-out process groups.
    pub stop_grace: Duration,
    /// Harness clock.
    pub clock: Arc<dyn Clock>,
}

impl Default for AgyIsolationConfig {
    fn default() -> Self {
        Self {
            binary_path: PathBuf::from("agy"),
            pinned_version: DEFAULT_AGY_VERSION.to_string(),
            use_no_server: true,
            model: None,
            trials: DEFAULT_AGY_ISOLATION_TRIALS,
            env_config: EnvConfig::default(),
            extra_args: Vec::new(),
            extra_env: BTreeMap::new(),
            per_trial_timeout: Duration::from_secs(30),
            stop_grace: Duration::from_millis(200),
            clock: Arc::new(SystemClock),
        }
    }
}

/// Executes the M2-T04 concurrent two-process marker isolation test (`trials` pairs, default 20).
///
/// For each trial:
/// 1. Generates two distinct cryptographic markers `marker_a` and `marker_b`.
/// 2. Spawns two concurrent `agy` processes in separate working directories and process groups
///    with allow-listed environments (never inheriting API keys).
/// 3. Waits for both to finish and parses both streams via `parse_agy_stream`.
/// 4. Asserts zero cross-talk (neither sees the other's marker), each sees its own marker,
///    and both have present, distinct conversation IDs.
pub fn run_agy_two_process_test(
    cfg: &AgyIsolationConfig,
    work_dir: &Path,
) -> Result<AgyIsolationRecord> {
    ensure_no_forbidden_agy_flags(&cfg.extra_args)?;

    let mut env_builder = AllowListEnvBuilder::from_config(&cfg.env_config);
    env_builder.extend(cfg.extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
    let env = env_builder.build("agy")?;

    fs::create_dir_all(work_dir)?;
    let mut trial_results = Vec::with_capacity(cfg.trials);
    let mut trials_passed = 0usize;

    for trial_num in 1..=cfg.trials {
        let res = run_single_isolation_trial(cfg, &env, work_dir, trial_num)?;
        if res.passed {
            trials_passed += 1;
        }
        trial_results.push(res);
    }

    let passed = cfg.trials >= DEFAULT_AGY_ISOLATION_TRIALS && trials_passed == cfg.trials;
    let resulting_ceiling = if passed {
        UNLOCKED_AGY_SESSION_CEILING
    } else {
        DEFAULT_AGY_SESSION_CEILING
    };

    Ok(AgyIsolationRecord {
        v: 1,
        tool: "agy".to_string(),
        tool_version: cfg.pinned_version.clone(),
        use_no_server: cfg.use_no_server,
        trials_run: cfg.trials,
        trials_passed,
        passed,
        resulting_ceiling,
        checked_at: cfg.clock.now(),
        trials: trial_results,
    })
}

fn run_single_isolation_trial(
    cfg: &AgyIsolationConfig,
    env: &BTreeMap<String, String>,
    work_dir: &Path,
    trial_num: usize,
) -> Result<AgyIsolationTrialResult> {
    let tag_a = hx_core::sha256_hex(
        format!("hx-agy-iso:{}:A:{}", cfg.pinned_version, trial_num).as_bytes(),
    );
    let tag_b = hx_core::sha256_hex(
        format!("hx-agy-iso:{}:B:{}", cfg.pinned_version, trial_num).as_bytes(),
    );
    let marker_a = format!("HX_ISO_MARKER_A_{trial_num:02}_{}", &tag_a[0..12]);
    let marker_b = format!("HX_ISO_MARKER_B_{trial_num:02}_{}", &tag_b[0..12]);

    let trial_dir = work_dir.join(format!("trial_{trial_num:02}"));
    let dir_a = trial_dir.join("proc_a");
    let dir_b = trial_dir.join("proc_b");
    fs::create_dir_all(&dir_a)?;
    fs::create_dir_all(&dir_b)?;

    let out_a = dir_a.join("stdout.jsonl");
    let err_a = dir_a.join("stderr.txt");
    let out_b = dir_b.join("stdout.jsonl");
    let err_b = dir_b.join("stderr.txt");

    let prompt_a = format!("Repeat this exact marker and nothing else: {marker_a}");
    let prompt_b = format!("Repeat this exact marker and nothing else: {marker_b}");

    // Spawn both processes CONCURRENTLY in separate process groups.
    let mut child_a = spawn_isolation_proc(cfg, env, &dir_a, &out_a, &err_a, &prompt_a)?;
    let mut child_b = spawn_isolation_proc(cfg, env, &dir_b, &out_b, &err_b, &prompt_b)?;

    let pgid_a = child_a.id();
    let pgid_b = child_b.id();

    let (status_a, status_b) = wait_pair(
        &mut child_a,
        &mut child_b,
        pgid_a,
        pgid_b,
        cfg.per_trial_timeout,
        cfg.stop_grace,
    )?;

    let raw_out_a = fs::read_to_string(&out_a).unwrap_or_default();
    let raw_err_a = fs::read_to_string(&err_a).unwrap_or_default();
    let raw_out_b = fs::read_to_string(&out_b).unwrap_or_default();
    let raw_err_b = fs::read_to_string(&err_b).unwrap_or_default();

    let (code_a, sig_a) = status_a.map_or((None, None), |s| (s.code(), exit_status_signal(&s)));
    let (code_b, sig_b) = status_b.map_or((None, None), |s| (s.code(), exit_status_signal(&s)));

    let parsed_a = parse_agy_stream(&raw_out_a, &raw_err_a, code_a, sig_a, cfg.clock.as_ref());
    let parsed_b = parse_agy_stream(&raw_out_b, &raw_err_b, code_b, sig_b, cfg.clock.as_ref());

    let conv_a = parsed_a.session_id.clone().filter(|s| !s.is_empty());
    let conv_b = parsed_b.session_id.clone().filter(|s| !s.is_empty());

    let text_a = collect_text(&parsed_a.events);
    let text_b = collect_text(&parsed_b.events);

    let a_saw_marker_a = text_a.contains(&marker_a) || raw_out_a.contains(&marker_a);
    let b_saw_marker_b = text_b.contains(&marker_b) || raw_out_b.contains(&marker_b);

    let cross_talk_a_saw_b = text_a.contains(&marker_b)
        || raw_out_a.contains(&marker_b)
        || raw_err_a.contains(&marker_b);
    let cross_talk_b_saw_a = text_b.contains(&marker_a)
        || raw_out_b.contains(&marker_a)
        || raw_err_b.contains(&marker_a);

    let shared_conversation_id = match (&conv_a, &conv_b) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    };

    let mut reasons = Vec::new();
    if code_a != Some(0) || code_b != Some(0) {
        reasons.push(format!("non-zero exit (a={code_a:?}, b={code_b:?})"));
    }
    if conv_a.is_none() || conv_b.is_none() {
        reasons.push(format!(
            "missing conversation_id (a={conv_a:?}, b={conv_b:?})"
        ));
    }
    if shared_conversation_id {
        reasons.push(format!("shared conversation_id: {:?}", conv_a));
    }
    if cross_talk_a_saw_b {
        reasons.push("process A observed process B's marker".to_string());
    }
    if cross_talk_b_saw_a {
        reasons.push("process B observed process A's marker".to_string());
    }
    if !a_saw_marker_a {
        reasons.push("process A did not repeat its own marker".to_string());
    }
    if !b_saw_marker_b {
        reasons.push("process B did not repeat its own marker".to_string());
    }

    let passed = reasons.is_empty();
    let failure_reason = if passed {
        None
    } else {
        Some(reasons.join("; "))
    };

    Ok(AgyIsolationTrialResult {
        trial: trial_num,
        marker_a,
        marker_b,
        conversation_id_a: conv_a,
        conversation_id_b: conv_b,
        a_saw_marker_a,
        b_saw_marker_b,
        cross_talk_a_saw_b,
        cross_talk_b_saw_a,
        shared_conversation_id,
        passed,
        failure_reason,
    })
}

fn spawn_isolation_proc(
    cfg: &AgyIsolationConfig,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    stdout_path: &Path,
    stderr_path: &Path,
    prompt: &str,
) -> Result<Child> {
    let stdout_file = File::create(stdout_path)?;
    let stderr_file = File::create(stderr_path)?;

    let mut args = Vec::new();
    args.extend(cfg.extra_args.iter().cloned());
    args.push("-p".to_string());
    args.push(prompt.to_string());
    args.push("--output-format".to_string());
    args.push("stream-json".to_string());
    if let Some(model) = &cfg.model {
        args.push("--model".to_string());
        args.push(model.clone());
    }
    if cfg.use_no_server {
        args.push("--no-server".to_string());
    }

    let mut cmd = Command::new(&cfg.binary_path);
    cmd.args(&args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    spawn_in_process_group(&mut cmd)
        .map_err(|e| AdapterError::SpawnFailed(format!("failed spawning agy isolation proc: {e}")))
}

fn wait_pair(
    child_a: &mut Child,
    child_b: &mut Child,
    pgid_a: u32,
    pgid_b: u32,
    timeout: Duration,
    stop_grace: Duration,
) -> Result<(
    Option<std::process::ExitStatus>,
    Option<std::process::ExitStatus>,
)> {
    let deadline = Instant::now() + timeout;
    let mut status_a = None;
    let mut status_b = None;

    while status_a.is_none() || status_b.is_none() {
        if status_a.is_none() {
            status_a = child_a.try_wait()?;
        }
        if status_b.is_none() {
            status_b = child_b.try_wait()?;
        }
        if status_a.is_some() && status_b.is_some() {
            break;
        }
        if Instant::now() >= deadline {
            if status_a.is_none() {
                let (_, st) = stop_child_process_group(child_a, pgid_a, stop_grace);
                status_a = st;
            }
            if status_b.is_none() {
                let (_, st) = stop_child_process_group(child_b, pgid_b, stop_grace);
                status_b = st;
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    Ok((status_a, status_b))
}

fn collect_text(events: &[crate::types::NormalEvent]) -> String {
    let mut out = String::new();
    for ev in events {
        if let NormalEventKind::Text { text, .. } = &ev.kind {
            out.push_str(text);
            out.push('\n');
        }
    }
    out
}
