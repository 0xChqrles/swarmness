//! Isolated runner for leg-written judge stages (D58, S7, M5-02, M5-T11).
//!
//! Guarantees:
//! - Runs every leg-written judge stage in a fresh isolated scratch directory (`0o700`), with
//!   a read-only copy of the staged input directory and NO direct handles to the ledger, audit,
//!   or credentials.
//! - Clears the entire inherited process environment (`env_clear`) and passes only a minimal
//!   allow-list (`PATH`, `LANG`, `TZ`, `HOME`, `TMPDIR`, plus `HX_NO_NETWORK=1` and loopback
//!   disabled proxy vars). Never exposes `HX_HOME`, ledger paths, audit paths, credentials, or
//!   API keys.
//! - On macOS, wraps execution with `/usr/bin/sandbox-exec` using a Seatbelt profile that
//!   enforces kernel-level `(deny network*)` and `(deny file-read* / file-write*)` over every
//!   forbidden path (`HX_HOME`, ledger, audit, credential files).
//! - On Linux, wraps execution with `bwrap` (bubblewrap) using a default-deny mount/network/PID
//!   namespace (`--unshare-net`, `--unshare-pid`, `--die-with-parent`, `--new-session`,
//!   `--clearenv`), binding ONLY `scratch_dir` read-write and minimal system roots + `pack_dir` +
//!   `staged_input` read-only. Never mounts `$HX_HOME`, ledger, audit vault, or credentials.
//! - Refuses any stage executable whose path escapes its allowed root (symlinks, `..`).
//! - Parses ONLY structured JSON output (`v == 1`) and returns a sanitized [`StepWorkerView`]
//!   containing zero free text, zero stderr, and zero leaked error strings for Zone W.

use crate::common::{
    copy_dir_readonly, default_safe_path, is_api_key_var, terminate_own_process_group,
    validate_no_api_keys, BenchError, Result, ScratchDir,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Maximum stdout bytes accepted from a judge stage before refusal.
pub const MAX_STAGE_STDOUT_BYTES: usize = 64 * 1024;

/// Default per-stage wall-clock timeout in seconds.
pub const DEFAULT_STAGE_TIMEOUT_SECS: u64 = 30;

/// Isolation policy applied when running a leg-written judge stage (D58 / S7).
#[derive(Debug, Clone)]
pub struct StepIsolationPolicy {
    /// Paths that the stage MUST NOT read or write (e.g. `HX_HOME`, ledger dir, audit dir,
    /// credential files). Enforced at OS sandbox level when available and checked against env.
    pub forbidden_paths: Vec<PathBuf>,
    /// Optional read-only pack directory (`HX_PACK_DIR`) when running a pack-bundled stage.
    /// Must never overlap with `forbidden_paths`.
    pub pack_dir: Option<PathBuf>,
    /// Deny all network access (default: `true`).
    pub deny_network: bool,
    /// Timeout per stage invocation.
    pub timeout: Duration,
    /// Optional explicit `PATH` override (defaults to `default_safe_path()`).
    pub path_var: Option<String>,
    /// Opt-in escape hatch ONLY for non-macOS CI environments lacking OS sandboxing.
    /// Defaults to `false` (fail-closed per D58/S7).
    pub allow_unsandboxed_for_tests: bool,
}

impl Default for StepIsolationPolicy {
    fn default() -> Self {
        Self {
            forbidden_paths: Vec::new(),
            pack_dir: None,
            deny_network: true,
            timeout: Duration::from_secs(DEFAULT_STAGE_TIMEOUT_SECS),
            path_var: None,
            allow_unsandboxed_for_tests: false,
        }
    }
}

impl StepIsolationPolicy {
    pub fn with_forbidden_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.forbidden_paths.push(path.into());
        self
    }

    pub fn with_pack_dir(mut self, pack_dir: impl Into<PathBuf>) -> Self {
        self.pack_dir = Some(pack_dir.into());
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_allow_unsandboxed_for_tests(mut self, allow: bool) -> Self {
        self.allow_unsandboxed_for_tests = allow;
        self
    }
}

/// Sanitized worker-facing view of a stage execution (Zone W safe: ZERO free text!).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepWorkerView {
    pub stage_id: String,
    pub passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    pub fired: bool,
}

/// Full Zone H result of running one isolated judge stage.
///
/// Only `worker_view` may ever be surfaced to Zone W; `audit_stdout` and `audit_stderr` stay
/// strictly inside Zone H.
#[derive(Debug, Clone)]
pub struct StepRunResult {
    pub worker_view: StepWorkerView,
    pub exit_code: i32,
    pub timed_out: bool,
    pub sandbox_applied: bool,
    pub parsed_json: Option<Value>,
    /// Zone H only — NEVER pass to workers.
    pub audit_stdout: String,
    /// Zone H only — NEVER pass to workers.
    pub audit_stderr: String,
    pub matched_items: Vec<String>,
}

/// Verify that `stage_exe` lies cleanly inside `allowed_root` without escaping via `..` or symlinks.
pub fn validate_stage_executable_path(allowed_root: &Path, stage_exe: &Path) -> Result<PathBuf> {
    let canonical_root = fs::canonicalize(allowed_root).map_err(|e| {
        BenchError::Refused(format!(
            "stage_escape: allowed root '{}' unreadable: {e}",
            allowed_root.display()
        ))
    })?;

    for comp in stage_exe.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(BenchError::Refused(format!(
                "stage_escape: stage path '{}' contains '..'",
                stage_exe.display()
            )));
        }
    }

    let resolved_raw = if stage_exe.is_absolute() {
        stage_exe.to_path_buf()
    } else {
        allowed_root.join(stage_exe)
    };

    let meta = fs::symlink_metadata(&resolved_raw).map_err(|e| {
        BenchError::Refused(format!(
            "stage_escape: stage executable '{}' missing: {e}",
            resolved_raw.display()
        ))
    })?;
    if meta.file_type().is_symlink() {
        return Err(BenchError::Refused(format!(
            "stage_escape: stage executable '{}' must not be a symlink",
            resolved_raw.display()
        )));
    }
    if !meta.is_file() {
        return Err(BenchError::Refused(format!(
            "stage_escape: stage executable '{}' is not a regular file",
            resolved_raw.display()
        )));
    }
    #[cfg(unix)]
    if meta.permissions().mode() & 0o111 == 0 {
        return Err(BenchError::Refused(format!(
            "stage_escape: stage executable '{}' is not executable",
            resolved_raw.display()
        )));
    }

    let canonical_exe = fs::canonicalize(&resolved_raw)?;
    if !canonical_exe.starts_with(&canonical_root) {
        return Err(BenchError::Refused(format!(
            "stage_escape: stage executable '{}' escapes allowed root '{}'",
            canonical_exe.display(),
            canonical_root.display()
        )));
    }

    Ok(canonical_exe)
}

/// Build the strictly cleared, allow-listed environment for a leg-written judge stage (D58 / S7).
///
/// Guarantees:
/// - No `HX_HOME`, no ledger/audit/credential variables, no API keys, no inherited secrets.
/// - Network proxy variables pointed to dead loopback `127.0.0.1:0` and `HX_NO_NETWORK=1`.
pub fn build_isolated_stage_env(
    scratch_dir: &Path,
    policy: &StepIsolationPolicy,
) -> Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    env.insert(
        "PATH".to_string(),
        policy.path_var.clone().unwrap_or_else(default_safe_path),
    );
    env.insert("LANG".to_string(), "C.UTF-8".to_string());
    env.insert("TZ".to_string(), "UTC".to_string());
    env.insert("HOME".to_string(), scratch_dir.display().to_string());
    env.insert("TMPDIR".to_string(), scratch_dir.display().to_string());
    env.insert("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string());
    env.insert("HX_STEP_SANDBOX".to_string(), "1".to_string());

    if policy.deny_network {
        env.insert("HX_NO_NETWORK".to_string(), "1".to_string());
        env.insert("HTTP_PROXY".to_string(), "http://127.0.0.1:0".to_string());
        env.insert("HTTPS_PROXY".to_string(), "http://127.0.0.1:0".to_string());
        env.insert("ALL_PROXY".to_string(), "http://127.0.0.1:0".to_string());
        env.insert("NO_PROXY".to_string(), "".to_string());
    }

    if let Some(ref pack_dir) = policy.pack_dir {
        let canonical_pack = fs::canonicalize(pack_dir).unwrap_or_else(|_| pack_dir.clone());
        for forbidden in &policy.forbidden_paths {
            let canonical_f = fs::canonicalize(forbidden).unwrap_or_else(|_| forbidden.clone());
            if canonical_pack.starts_with(&canonical_f) || canonical_f.starts_with(&canonical_pack)
            {
                return Err(BenchError::EnvViolation(format!(
                    "pack_dir '{}' overlaps forbidden path '{}'",
                    canonical_pack.display(),
                    canonical_f.display()
                )));
            }
        }
        env.insert(
            "HX_PACK_DIR".to_string(),
            canonical_pack.display().to_string(),
        );
    }

    // Defensive check: ensure zero forbidden or API-key env vars exist.
    for key in env.keys() {
        let upper = key.to_ascii_uppercase();
        if is_api_key_var(&upper)
            || upper == "HX_HOME"
            || upper.contains("CREDENTIAL")
            || upper.contains("SECRET")
            || upper.contains("TOKEN")
            || upper.contains("AUDIT")
            || upper.contains("LEDGER")
        {
            return Err(BenchError::EnvViolation(format!(
                "forbidden environment variable '{key}' in isolated step environment"
            )));
        }
    }
    validate_no_api_keys(&env)?;
    Ok(env)
}

/// Build a default-deny macOS Seatbelt profile that allow-lists ONLY:
/// - read+write inside `scratch_dir` (except read-only `staged_input`)
/// - read-only inside `allowed_root`, `staged_input`, and optional `pack_dir`
/// - minimal system libraries/interpreters (`/usr`, `/bin`, `/sbin`, `/System`, `/Library`,
///   `/opt/homebrew`, `/private/etc`, `/private/var/db`, `/dev`)
/// - and explicitly denies every `forbidden_paths` entry and all network access last so
///   explicit denials always take precedence.
#[cfg(target_os = "macos")]
fn build_macos_seatbelt_profile(
    scratch_dir: &Path,
    staged_input: &Path,
    allowed_root: &Path,
    policy: &StepIsolationPolicy,
) -> String {
    let mut profile = String::from(
        "(version 1)\n\
         (deny default)\n\
         (allow process-exec)\n\
         (allow process-fork)\n\
         (allow process-info*)\n\
         (allow signal (target self))\n\
         (allow sysctl-read)\n\
         (allow mach-lookup)\n\
         (allow file-read-metadata)\n\
         (allow file-map-executable)\n\
         (allow file-read*\n\
           (literal \"/\")\n\
           (subpath \"/usr\")\n\
           (subpath \"/bin\")\n\
           (subpath \"/sbin\")\n\
           (subpath \"/System\")\n\
           (subpath \"/Library\")\n\
           (subpath \"/opt/homebrew\")\n\
           (subpath \"/private/etc\")\n\
           (subpath \"/private/var/db\")\n\
           (subpath \"/dev\")\n",
    );

    let add_path_variants = |p: &Path, out: &mut Vec<String>| {
        let raw = escape_seatbelt_str(&p.display().to_string());
        if !out.contains(&raw) {
            out.push(raw);
        }
        if let Ok(canon) = fs::canonicalize(p) {
            let cs = escape_seatbelt_str(&canon.display().to_string());
            if !out.contains(&cs) {
                out.push(cs);
            }
        }
    };

    let mut ro_paths = Vec::new();
    add_path_variants(scratch_dir, &mut ro_paths);
    add_path_variants(staged_input, &mut ro_paths);
    add_path_variants(allowed_root, &mut ro_paths);
    if let Some(ref pack_dir) = policy.pack_dir {
        add_path_variants(pack_dir, &mut ro_paths);
    }
    for p in &ro_paths {
        profile.push_str(&format!("  (subpath \"{p}\")\n"));
    }
    profile.push_str(")\n");

    let mut rw_paths = Vec::new();
    add_path_variants(scratch_dir, &mut rw_paths);
    profile.push_str("(allow file-write*\n  (literal \"/dev/null\")\n");
    for p in &rw_paths {
        profile.push_str(&format!("  (subpath \"{p}\")\n"));
    }
    profile.push_str(")\n");

    // Keep staged input read-only even inside scratch_dir.
    let mut input_paths = Vec::new();
    add_path_variants(staged_input, &mut input_paths);
    for p in &input_paths {
        profile.push_str(&format!("(deny file-write* (subpath \"{p}\"))\n"));
    }

    // Explicit denials come last so they override any broader allow rule.
    if policy.deny_network {
        profile.push_str("(deny network*)\n");
    }
    for path in &policy.forbidden_paths {
        let mut variants = Vec::new();
        add_path_variants(path, &mut variants);
        for escaped in variants {
            profile.push_str(&format!(
                "(deny file-read* (subpath \"{escaped}\"))\n\
                 (deny file-write* (subpath \"{escaped}\"))\n\
                 (deny file-read* (literal \"{escaped}\"))\n\
                 (deny file-write* (literal \"{escaped}\"))\n"
            ));
        }
    }
    profile
}

#[cfg(target_os = "macos")]
fn escape_seatbelt_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Write a Python `sitecustomize.py` defense-in-depth guard inside `scratch_dir/pyguard/`
/// that denies network sockets and denies opening any forbidden path even on platforms without
/// macOS Seatbelt.
fn write_python_sandbox_guard(scratch_dir: &Path, policy: &StepIsolationPolicy) -> Result<PathBuf> {
    let guard_dir = scratch_dir.join("pyguard");
    fs::create_dir_all(&guard_dir)?;
    let forbidden_json = serde_json::to_string(
        &policy
            .forbidden_paths
            .iter()
            .flat_map(|p| {
                let mut v = vec![p.display().to_string()];
                if let Ok(c) = fs::canonicalize(p) {
                    v.push(c.display().to_string());
                }
                v
            })
            .collect::<Vec<_>>(),
    )?;
    let deny_net = if policy.deny_network { "True" } else { "False" };
    let script = format!(
        r#"import builtins, io, os, sys
_FORBIDDEN = [os.path.realpath(p) for p in {forbidden_json}]
_DENY_NET = {deny_net}

def _check_path(path):
    if not isinstance(path, (str, bytes, os.PathLike)):
        return
    try:
        s = os.fsdecode(path)
        rp = os.path.realpath(s)
    except Exception:
        return
    for f in _FORBIDDEN:
        if rp == f or rp.startswith(f + os.sep):
            raise PermissionError(f"step sandbox denied access to forbidden path")

_orig_open = builtins.open
def _guarded_open(file, *args, **kwargs):
    _check_path(file)
    return _orig_open(file, *args, **kwargs)
builtins.open = _guarded_open

_orig_io_open = io.open
def _guarded_io_open(file, *args, **kwargs):
    _check_path(file)
    return _orig_io_open(file, *args, **kwargs)
io.open = _guarded_io_open

if _DENY_NET:
    import socket
    def _deny_socket(*args, **kwargs):
        raise PermissionError("step sandbox denied network access")
    socket.socket = _deny_socket
    socket.create_connection = _deny_socket
"#
    );
    fs::write(guard_dir.join("sitecustomize.py"), script)?;
    Ok(guard_dir)
}

/// Run a judge stage executable in isolation (D58 / S7).
///
/// - Validates `stage_exe` resides inside `allowed_root` (no symlinks, no `..`).
/// - Copies `input_dir` read-only into a fresh scratch directory.
/// - Clears the environment and enforces OS sandbox + Python guard.
/// - Parses structured JSON (`v == 1`) and returns a sanitized `StepWorkerView` that leaks
///   ZERO free text to workers.
pub fn run_isolated_stage(
    stage_id: &str,
    allowed_root: &Path,
    stage_exe: &Path,
    input_dir: &Path,
    extra_args: &[String],
    policy: &StepIsolationPolicy,
) -> Result<StepRunResult> {
    let canonical_exe = validate_stage_executable_path(allowed_root, stage_exe)?;

    let scratch = ScratchDir::new("step")?;
    #[cfg(unix)]
    let _ = fs::set_permissions(scratch.path(), fs::Permissions::from_mode(0o700));

    let staged_input = scratch.path().join("input");
    copy_dir_readonly(input_dir, &staged_input)?;

    let mut env = build_isolated_stage_env(scratch.path(), policy)?;
    let pyguard_dir = write_python_sandbox_guard(scratch.path(), policy)?;
    env.insert("PYTHONPATH".to_string(), pyguard_dir.display().to_string());

    let mut args: Vec<String> = vec![staged_input.display().to_string()];
    args.extend(extra_args.iter().cloned());

    let (mut cmd, sandbox_applied) = build_sandboxed_command(
        &canonical_exe,
        &args,
        scratch.path(),
        &staged_input,
        allowed_root,
        &env,
        policy,
    )?;
    cmd.current_dir(scratch.path())
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd.spawn()?;
    let child_pid = child.id();

    // Drain stdout and stderr concurrently with bounded readers so >64 KiB output never deadlocks.
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let max_cap = (MAX_STAGE_STDOUT_BYTES as u64).saturating_add(1);
    let stdout_handle = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(out) = stdout_pipe {
            let _ = out.take(max_cap).read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(err) = stderr_pipe {
            let _ = err.take(max_cap).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + policy.timeout;
    let mut timed_out = false;

    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            terminate_own_process_group(child_pid, 200);
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();
    let exit_code = status.code().unwrap_or(-1);

    if stdout_bytes.len() > MAX_STAGE_STDOUT_BYTES {
        return Ok(StepRunResult {
            worker_view: StepWorkerView {
                stage_id: stage_id.to_string(),
                passed: false,
                refusal_reason: Some(format!("gate:{stage_id}")),
                score: None,
                fired: true,
            },
            exit_code,
            timed_out,
            sandbox_applied,
            parsed_json: None,
            audit_stdout: String::from_utf8_lossy(&stdout_bytes[..MAX_STAGE_STDOUT_BYTES])
                .into_owned(),
            audit_stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
            matched_items: Vec::new(),
        });
    }

    let stdout_str = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr_str = String::from_utf8_lossy(&stderr_bytes).into_owned();

    if timed_out {
        return Ok(StepRunResult {
            worker_view: StepWorkerView {
                stage_id: stage_id.to_string(),
                passed: false,
                refusal_reason: Some(format!("gate:{stage_id}")),
                score: None,
                fired: true,
            },
            exit_code,
            timed_out: true,
            sandbox_applied,
            parsed_json: None,
            audit_stdout: stdout_str,
            audit_stderr: stderr_str,
            matched_items: Vec::new(),
        });
    }

    // Parse structured JSON only; refuse free text or missing schema version.
    let parsed_json = stdout_str
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|v| v.is_object() && v.get("v").and_then(Value::as_u64) == Some(1));

    let (passed, fired, score, matched_items) = match &parsed_json {
        Some(val) => {
            let ok_flag = val.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let fired_flag = val
                .get("fired")
                .and_then(Value::as_bool)
                .unwrap_or(!ok_flag);
            let score = val
                .get("score")
                .and_then(Value::as_f64)
                .filter(|s| s.is_finite());
            let matched = val
                .get("matched_items")
                .or_else(|| val.get("failed_items"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            (
                exit_code == 0 && ok_flag && !fired_flag,
                fired_flag,
                score,
                matched,
            )
        }
        None => (false, true, None, Vec::new()),
    };

    // Sanitized worker view NEVER carries free text, error strings, stdout, or stderr!
    let worker_view = StepWorkerView {
        stage_id: stage_id.to_string(),
        passed,
        refusal_reason: if passed {
            None
        } else {
            Some(format!("gate:{stage_id}"))
        },
        score,
        fired,
    };

    Ok(StepRunResult {
        worker_view,
        exit_code,
        timed_out: false,
        sandbox_applied,
        parsed_json,
        audit_stdout: stdout_str,
        audit_stderr: stderr_str,
        matched_items,
    })
}

/// Build a strict default-deny Linux `bwrap` (bubblewrap) argument list for a leg-written
/// judge stage (D58 / D68 / S7).
///
/// Guarantees:
/// - Network namespace isolated (`--unshare-net`), PID namespace isolated (`--unshare-pid`),
///   lifecycle tied to parent (`--die-with-parent`, `--new-session`), and environment wiped
///   (`--clearenv`).
/// - Minimal read-only system roots (`/usr`, `/bin`, `/lib`, plus `/lib64`, `/etc/alternatives`,
///   and `/etc/ld.so.cache` when present), `/proc`, `/dev`, and fresh `--tmpfs /tmp`.
/// - `scratch_dir` is the ONLY writable host `--bind` directory (`--chdir <scratch_dir>`).
/// - `pack_dir` (when set) and `staged_input` are mounted strictly `--ro-bind` (with
///   `staged_input` bound after `scratch_dir` so it remains read-only even inside `scratch_dir`).
/// - Never mounts `$HX_HOME`, ledger, audit vault, `~/.ssh`, `~/.claude`, `~/.codex`, or any
///   credential directory.
pub fn build_bwrap_args(
    exe: &Path,
    args: &[String],
    scratch_dir: &Path,
    staged_input: &Path,
    pack_dir: Option<&Path>,
) -> Vec<String> {
    build_bwrap_args_internal(exe, args, scratch_dir, staged_input, pack_dir, true, None)
}

fn build_bwrap_args_internal(
    exe: &Path,
    args: &[String],
    scratch_dir: &Path,
    staged_input: &Path,
    pack_dir: Option<&Path>,
    deny_network: bool,
    env: Option<&BTreeMap<String, String>>,
) -> Vec<String> {
    let mut out = Vec::new();
    if deny_network {
        out.push("--unshare-net".to_string());
    }
    out.push("--unshare-pid".to_string());
    out.push("--die-with-parent".to_string());
    out.push("--new-session".to_string());
    out.push("--clearenv".to_string());

    if let Some(env_map) = env {
        for (k, v) in env_map {
            out.push("--setenv".to_string());
            out.push(k.clone());
            out.push(v.clone());
        }
    }

    // Minimal read-only system roots.
    for root in ["/usr", "/bin", "/lib"] {
        out.push("--ro-bind".to_string());
        out.push(root.to_string());
        out.push(root.to_string());
    }
    for opt_root in ["/lib64", "/etc/alternatives", "/etc/ld.so.cache"] {
        if Path::new(opt_root).exists() {
            out.push("--ro-bind".to_string());
            out.push(opt_root.to_string());
            out.push(opt_root.to_string());
        }
    }

    out.push("--proc".to_string());
    out.push("/proc".to_string());
    out.push("--dev".to_string());
    out.push("/dev".to_string());
    out.push("--tmpfs".to_string());
    out.push("/tmp".to_string());

    // `scratch_dir` is the ONLY writable host directory (`--bind`).
    // Placed after `--tmpfs /tmp` so scratch dirs under `/tmp` remain mounted, and before
    // `--ro-bind staged_input` so `staged_input` overlays as read-only even inside `scratch_dir`.
    let scratch_s = scratch_dir.display().to_string();
    out.push("--bind".to_string());
    out.push(scratch_s.clone());
    out.push(scratch_s.clone());

    if let Some(pack) = pack_dir {
        let pack_s = pack.display().to_string();
        out.push("--ro-bind".to_string());
        out.push(pack_s.clone());
        out.push(pack_s);
    }

    let input_s = staged_input.display().to_string();
    out.push("--ro-bind".to_string());
    out.push(input_s.clone());
    out.push(input_s);

    // If the stage executable itself lives outside the already-bound read-only roots (e.g. an
    // isolated stage directory without `pack_dir`), bind only that single executable read-only.
    let exe_already_bound = exe.starts_with(scratch_dir)
        || exe.starts_with(staged_input)
        || pack_dir.is_some_and(|p| exe.starts_with(p))
        || exe.starts_with("/usr")
        || exe.starts_with("/bin")
        || exe.starts_with("/lib")
        || exe.starts_with("/lib64");
    if !exe_already_bound {
        let exe_s = exe.display().to_string();
        out.push("--ro-bind".to_string());
        out.push(exe_s.clone());
        out.push(exe_s);
    }

    out.push("--chdir".to_string());
    out.push(scratch_s);
    out.push("--".to_string());
    out.push(exe.display().to_string());
    out.extend(args.iter().cloned());
    out
}

/// Detect the Linux `bwrap` binary in standard locations (`/usr/bin/bwrap`, `/bin/bwrap`)
/// or on `PATH`.
#[cfg(target_os = "linux")]
fn detect_bwrap_binary() -> Option<PathBuf> {
    for candidate in ["/usr/bin/bwrap", "/bin/bwrap"] {
        let p = Path::new(candidate);
        if is_executable_file(p) {
            return Some(p.to_path_buf());
        }
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let p = dir.join("bwrap");
            if is_executable_file(&p) {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn is_executable_file(p: &Path) -> bool {
    fs::metadata(p)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

fn build_sandboxed_command(
    canonical_exe: &Path,
    args: &[String],
    scratch_dir: &Path,
    staged_input: &Path,
    allowed_root: &Path,
    env: &BTreeMap<String, String>,
    policy: &StepIsolationPolicy,
) -> Result<(Command, bool)> {
    #[cfg(target_os = "macos")]
    {
        let _ = env;
        let sandbox_exec = Path::new("/usr/bin/sandbox-exec");
        if sandbox_exec.is_file() {
            let profile =
                build_macos_seatbelt_profile(scratch_dir, staged_input, allowed_root, policy);
            let mut cmd = Command::new(sandbox_exec);
            cmd.arg("-p").arg(profile).arg(canonical_exe).args(args);
            return Ok((cmd, true));
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _ = allowed_root;
        if let Some(bwrap_bin) = detect_bwrap_binary() {
            let bwrap_args = build_bwrap_args_internal(
                canonical_exe,
                args,
                scratch_dir,
                staged_input,
                policy.pack_dir.as_deref(),
                policy.deny_network,
                Some(env),
            );
            let mut cmd = Command::new(bwrap_bin);
            cmd.args(bwrap_args);
            return Ok((cmd, true));
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = (scratch_dir, staged_input, allowed_root, env);
    if !policy.allow_unsandboxed_for_tests {
        return Err(BenchError::Refused(
            "sandbox_unavailable: OS sandbox is required to execute leg-written judge stages (D58/S7)"
                .to_string(),
        ));
    }
    let mut cmd = Command::new(canonical_exe);
    cmd.args(args);
    Ok((cmd, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn env_excludes_hx_home_credentials_and_api_keys() {
        let tmp = TempDir::new().unwrap();
        let policy = StepIsolationPolicy::default();
        let env = build_isolated_stage_env(tmp.path(), &policy).unwrap();
        assert!(!env.contains_key("HX_HOME"));
        assert!(!env.contains_key("HX_CREDENTIAL_FILE"));
        assert!(!env.contains_key("OPENAI_API_KEY"));
        assert_eq!(env.get("HX_NO_NETWORK").map(String::as_str), Some("1"));
        assert_eq!(env.get("HX_STEP_SANDBOX").map(String::as_str), Some("1"));
    }

    #[test]
    fn rejects_symlink_escape() {
        let tmp = TempDir::new().unwrap();
        let allowed = tmp.path().join("judge");
        fs::create_dir_all(&allowed).unwrap();
        let outside = tmp.path().join("evil.sh");
        fs::write(&outside, "#!/bin/sh\necho '{\"v\":1,\"ok\":true}'\n").unwrap();
        #[cfg(unix)]
        {
            fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink(&outside, allowed.join("link_stage")).unwrap();
        }
        let err = validate_stage_executable_path(&allowed, &allowed.join("link_stage"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("stage_escape"), "unexpected error: {err}");
    }

    #[test]
    fn build_bwrap_args_enforces_default_deny_isolation_and_single_rw_bind() {
        let scratch = Path::new("/tmp/hx-step-scratch");
        let staged_input = Path::new("/tmp/hx-step-scratch/input");
        let pack_dir = Path::new("/opt/packs/toy");
        let exe = Path::new("/opt/packs/toy/stages/check.py");
        let args = vec![staged_input.display().to_string(), "--strict".to_string()];

        let bwrap_args = build_bwrap_args(exe, &args, scratch, staged_input, Some(pack_dir));

        // Core isolation flags present.
        assert!(bwrap_args.iter().any(|a| a == "--unshare-net"));
        assert!(bwrap_args.iter().any(|a| a == "--unshare-pid"));
        assert!(bwrap_args.iter().any(|a| a == "--die-with-parent"));
        assert!(bwrap_args.iter().any(|a| a == "--new-session"));
        assert!(bwrap_args.iter().any(|a| a == "--clearenv"));

        // Minimal virtual mounts and read-only system roots.
        assert!(bwrap_args.windows(2).any(|w| w == ["--proc", "/proc"]));
        assert!(bwrap_args.windows(2).any(|w| w == ["--dev", "/dev"]));
        assert!(bwrap_args.windows(2).any(|w| w == ["--tmpfs", "/tmp"]));
        assert!(bwrap_args
            .windows(3)
            .any(|w| w == ["--ro-bind", "/usr", "/usr"]));
        assert!(bwrap_args
            .windows(3)
            .any(|w| w == ["--ro-bind", "/bin", "/bin"]));
        assert!(bwrap_args
            .windows(3)
            .any(|w| w == ["--ro-bind", "/lib", "/lib"]));

        // `pack_dir` and `staged_input` are strictly read-only.
        assert!(bwrap_args
            .windows(3)
            .any(|w| w == ["--ro-bind", "/opt/packs/toy", "/opt/packs/toy"]));
        assert!(bwrap_args.windows(3).any(|w| w
            == [
                "--ro-bind",
                "/tmp/hx-step-scratch/input",
                "/tmp/hx-step-scratch/input"
            ]));

        // `--bind` appears EXACTLY ONCE, and ONLY for `scratch_dir`.
        let bind_positions: Vec<usize> = bwrap_args
            .iter()
            .enumerate()
            .filter_map(|(i, a)| if a == "--bind" { Some(i) } else { None })
            .collect();
        assert_eq!(bind_positions.len(), 1, "only scratch_dir may be writable");
        let bp = bind_positions[0];
        assert_eq!(bwrap_args[bp + 1], "/tmp/hx-step-scratch");
        assert_eq!(bwrap_args[bp + 2], "/tmp/hx-step-scratch");

        // `--ro-bind staged_input` MUST come AFTER `--bind scratch_dir` so input stays read-only.
        let ro_input_pos = bwrap_args
            .windows(3)
            .position(|w| {
                w == [
                    "--ro-bind",
                    "/tmp/hx-step-scratch/input",
                    "/tmp/hx-step-scratch/input",
                ]
            })
            .expect("staged_input must be --ro-bind");
        assert!(
            ro_input_pos > bp,
            "staged_input --ro-bind must come after scratch_dir --bind"
        );

        // `--chdir <scratch_dir>` and `-- <exe> <args...>`.
        assert!(bwrap_args
            .windows(2)
            .any(|w| w == ["--chdir", "/tmp/hx-step-scratch"]));
        let sep_pos = bwrap_args.iter().position(|a| a == "--").unwrap();
        assert_eq!(bwrap_args[sep_pos + 1], "/opt/packs/toy/stages/check.py");
        assert_eq!(bwrap_args[sep_pos + 2], "/tmp/hx-step-scratch/input");
        assert_eq!(bwrap_args[sep_pos + 3], "--strict");

        // Never mounts `$HX_HOME`, ledger, audit vault, or credential paths.
        let joined = bwrap_args.join(" ");
        for forbidden in [
            "HX_HOME",
            "ledger",
            "audit",
            ".ssh",
            ".claude",
            ".codex",
            ".config",
            "credentials",
            "/root",
            "/home",
        ] {
            assert!(
                !joined.contains(forbidden),
                "bwrap args must never mount forbidden token '{forbidden}': {joined}"
            );
        }
    }
}
