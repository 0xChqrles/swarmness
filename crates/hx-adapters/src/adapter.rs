//! What every tool of a vendor can be asked ([`Adapter`]), and the start and end of its processes.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Output, Stdio};
use std::sync::{mpsc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Default timeout for `--version` and quota probe subprocesses (15 seconds).
pub const DEFAULT_PROBE_TIMEOUT_MS: u64 = 15_000;

/// Maximum bytes captured per pipe (stdout/stderr) by `run_command_with_timeout` / probes
/// while still draining to EOF so the child never deadlocks on a full pipe buffer.
pub const MAX_PROBE_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::claude::extract_version_token;
use crate::env::{scan_env_for_api_keys, scan_process_env_for_api_keys};
use crate::error::{AdapterError, Result};
use crate::types::{
    LegStartSpec, ParsedStream, PreflightOutcome, PreflightRefusalReason, QuotaProbeRow,
    SessionHandle,
};

/// What hx does with the tool of a vendor (`docs/spec/tools.md`).
pub trait Adapter: Send + Sync {
    /// Short provider/tool name (`"claude"`, `"codex"`, `"agy"`).
    fn tool_name(&self) -> &str;

    /// Whether a session can start. It asks no model.
    fn preflight(&self) -> PreflightOutcome;

    /// Reads current usage per plan window without starting a conversation where supported.
    fn probe_quota(&self) -> Result<Vec<QuotaProbeRow>>;

    /// Runs `preflight`, builds the allow-listed env, spawns the binary in its own process
    /// group with raw stdout/stderr audit files, and returns a handle immediately.
    fn start(&self, leg: &LegStartSpec) -> Result<SessionHandle>;

    /// Reads the raw vendor audit files for `handle` and returns the normalised stream.
    fn events(&self, handle: &SessionHandle) -> Result<ParsedStream>;

    /// Ends the session with everything it started: politely, then for good. Safe to repeat.
    fn stop(&self, handle: &mut SessionHandle) -> Result<()>;

    /// Non-blocking check whether the session process has exited, reaping it and updating
    /// `handle.exit_code` / `handle.signal` when tracked. Returns `Ok(true)` when exited.
    fn try_wait(&self, handle: &mut SessionHandle) -> Result<bool> {
        Ok(!is_process_group_alive(handle.pgid))
    }
}

/// The sessions that an adapter has started and that have not ended.
#[derive(Default)]
pub(crate) struct Sessions(Mutex<HashMap<u32, Child>>);

impl Sessions {
    fn all(&self) -> MutexGuard<'_, HashMap<u32, Child>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts `tool` in a process group of its own, with what it prints in two files.
    pub(crate) fn start(
        &self,
        tool: &mut Command,
        spec: &LegStartSpec,
        tool_version: String,
        started_at: DateTime<Utc>,
    ) -> Result<SessionHandle> {
        fs::create_dir_all(&spec.raw_dir)?;
        let raw_stdout = spec.raw_dir.join("stdout.jsonl");
        let raw_stderr = spec.raw_dir.join("stderr.txt");
        tool.current_dir(&spec.clone)
            .stdin(Stdio::null())
            .stdout(File::create(&raw_stdout)?)
            .stderr(File::create(&raw_stderr)?);
        let child =
            spawn_in_process_group(tool).map_err(|e| AdapterError::SpawnFailed(e.to_string()))?;
        let pid = child.id();
        self.all().insert(pid, child);
        Ok(SessionHandle {
            tool_version,
            pid,
            pgid: pid,
            raw_stdout,
            raw_stderr,
            started_at,
            exit_code: None,
            signal: None,
        })
    }

    /// Whether this one has ended. Then `handle` says how.
    pub(crate) fn have_ended(&self, handle: &mut SessionHandle) -> Result<bool> {
        let mut all = self.all();
        let Some(child) = all.get_mut(&handle.pid) else {
            return Ok(!is_process_group_alive(handle.pgid));
        };
        let Some(status) = child.try_wait()? else {
            return Ok(false);
        };
        all.remove(&handle.pid);
        note_end(handle, &status);
        Ok(true)
    }

    pub(crate) fn stop(&self, handle: &mut SessionHandle, grace: Duration) {
        // Taken out first: nobody else may ask how it ended meanwhile.
        let child = self.all().remove(&handle.pid);
        match child {
            Some(mut child) => {
                let (_, status) = stop_child_process_group(&mut child, handle.pgid, grace);
                if let Some(status) = status {
                    note_end(handle, &status);
                }
            }
            None => {
                stop_process_group(handle.pgid, grace);
            }
        }
    }
}

fn note_end(handle: &mut SessionHandle, status: &ExitStatus) {
    handle.exit_code = status.code();
    handle.signal = exit_status_signal(status);
}

/// What the tool says to `--version`, or why it said nothing.
fn version_of(ask: &mut Command, timeout: Duration) -> std::result::Result<String, String> {
    let output = run_command_with_timeout(ask, timeout, Duration::from_secs(2))
        .map_err(|e| format!("--version failed: {e}"))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        let code = output.status.code();
        return Err(format!("--version ended with {code:?}: {}", said.trim()));
    }
    let said = String::from_utf8_lossy(&output.stdout);
    Ok(extract_version_token(&said))
}

/// What is looked at before a session starts.
pub(crate) struct Check<'a> {
    pub(crate) tool: &'a str,
    pub(crate) binary: &'a Path,
    pub(crate) version: &'a str,
    pub(crate) flags: Result<()>,
    pub(crate) extra_args: &'a [String],
    /// For its answer to `--version`.
    pub(crate) timeout: Duration,
    /// In place of the environment of hx.
    pub(crate) parent_env: Option<&'a BTreeMap<String, String>>,
    /// The environment of the session.
    pub(crate) env: Result<BTreeMap<String, String>>,
    pub(crate) signed_in: bool,
    pub(crate) now: DateTime<Utc>,
}

/// Whether a session can start: the tool is there in the version that was found first, no API key
/// is near it, since that would be billed, and the account is signed in. It asks no model.
pub(crate) fn check_tool(c: Check) -> PreflightOutcome {
    let found = || -> std::result::Result<(), (PreflightRefusalReason, String)> {
        c.flags
            .map_err(|e| (PreflightRefusalReason::BareFlagForbidden, e.to_string()))?;
        if !c.binary.is_file() {
            let words = format!("binary not found at {}", c.binary.display());
            return Err((PreflightRefusalReason::BinaryMissing, words));
        }
        let keys = match c.parent_env {
            Some(env) => scan_env_for_api_keys(env),
            None => scan_process_env_for_api_keys(),
        };
        if !keys.is_empty() {
            return Err((PreflightRefusalReason::ApiKeyPresent, keys.join(",")));
        }
        let env = match c.env {
            Err(AdapterError::PreflightRefused { reason, detail, .. }) => {
                return Err((reason, detail.unwrap_or_default()))
            }
            env => env.unwrap_or_default(),
        };
        let mut ask = Command::new(c.binary);
        ask.args(c.extra_args)
            .arg("--version")
            .env_clear()
            .envs(env);
        let version = version_of(&mut ask, c.timeout)
            .map_err(|words| (PreflightRefusalReason::BinaryMissing, words))?;
        if version != c.version {
            let words = format!("it was {}, now it is {version}", c.version);
            return Err((PreflightRefusalReason::VersionChanged, words));
        }
        if !c.signed_in {
            let words = format!("no sign-in for {}", c.tool);
            return Err((PreflightRefusalReason::NotSignedIn, words));
        }
        Ok(())
    };
    match found() {
        Ok(()) => PreflightOutcome::ok(c.tool, c.version, c.now),
        Err((reason, words)) => PreflightOutcome::refused(c.tool, reason, Some(words), c.now),
    }
}

/// Spawns `cmd` in its own dedicated process group (`pgid == pid`).
pub fn spawn_in_process_group(cmd: &mut Command) -> io::Result<Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()
}

/// Checks whether ANY process in process group `pgid` is still alive.
#[cfg(unix)]
pub fn is_process_group_alive(pgid: u32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pgid == 0 || pgid > i32::MAX as u32 {
        return false;
    }
    let neg_pgid = -(pgid as i32);
    // SAFETY: POSIX `kill(-pgid, 0)` checks whether any process in group `pgid` exists
    // without delivering any signal.
    let rc = unsafe { kill(neg_pgid, 0) };
    if rc == 0 {
        has_living_member(pgid)
    } else {
        // EPERM (1) means a process in the group exists.
        io::Error::last_os_error().raw_os_error() == Some(1)
    }
}

/// In a container nobody may collect what has ended, and it keeps its place in the group for ever.
#[cfg(target_os = "linux")]
fn has_living_member(pgid: u32) -> bool {
    let all = crate::proc::all().into_iter().filter_map(crate::proc::stat);
    all.into_iter().any(|s| s.group == pgid && !s.has_ended)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn has_living_member(_pgid: u32) -> bool {
    true
}

#[cfg(not(unix))]
pub fn is_process_group_alive(_pgid: u32) -> bool {
    false
}

/// Reaps any exited child processes in process group `pgid` belonging to the current process
/// so zombies do not keep `kill(-pgid, 0)` returning alive.
#[cfg(unix)]
fn reap_process_group_nonblocking(pgid: u32) {
    extern "C" {
        fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    }
    const WNOHANG: i32 = 1;
    if pgid == 0 || pgid > i32::MAX as u32 {
        return;
    }
    let neg_pgid = -(pgid as i32);
    let mut status: i32 = 0;
    loop {
        // SAFETY: Non-blocking POSIX `waitpid(-pgid, &mut status, WNOHANG)` reaps exited children
        // of this process in group `pgid` only.
        let rc = unsafe { waitpid(neg_pgid, &mut status, WNOHANG) };
        if rc <= 0 {
            break;
        }
    }
}

/// Terminates ONLY the process group `pgid` (SIGTERM, wait up to `grace`, then SIGKILL)
/// when the caller owns the group-leader `Child`.
///
/// Reaps the group-leader exclusively via `child.try_wait()` so Rust's `Child` captures
/// the real `ExitStatus` (`exit_code` / `signal`) without `ECHILD` or PID-reuse hazards,
/// while still signalling `-pgid` to terminate any grandchildren in the process group.
///
/// Returns `(group_gone, leader_status)`.
#[cfg(unix)]
pub fn stop_child_process_group(
    child: &mut Child,
    pgid: u32,
    grace: Duration,
) -> (bool, Option<ExitStatus>) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGTERM: i32 = 15;
    const SIGKILL: i32 = 9;

    let mut leader_status = child.try_wait().ok().flatten();

    if pgid == 0 || pgid > i32::MAX as u32 {
        return (true, leader_status);
    }

    if leader_status.is_some() {
        reap_process_group_nonblocking(pgid);
        if !is_process_group_alive(pgid) {
            return (true, leader_status);
        }
    }

    let neg_pgid = -(pgid as i32);
    // SAFETY: Sends SIGTERM exclusively to our own spawned process group `-pgid`.
    unsafe {
        let _ = kill(neg_pgid, SIGTERM);
    }

    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if leader_status.is_none() {
            leader_status = child.try_wait().ok().flatten();
        }
        if leader_status.is_some() {
            reap_process_group_nonblocking(pgid);
            if !is_process_group_alive(pgid) {
                return (true, leader_status);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    // SAFETY: Escalates to SIGKILL on our own spawned process group `-pgid` after grace period.
    unsafe {
        let _ = kill(neg_pgid, SIGKILL);
    }

    let kill_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < kill_deadline {
        if leader_status.is_none() {
            leader_status = child.try_wait().ok().flatten();
        }
        if leader_status.is_some() {
            reap_process_group_nonblocking(pgid);
            if !is_process_group_alive(pgid) {
                return (true, leader_status);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    if leader_status.is_none() {
        leader_status = child.try_wait().ok().flatten();
    }
    if leader_status.is_some() {
        reap_process_group_nonblocking(pgid);
    }
    (!is_process_group_alive(pgid), leader_status)
}

#[cfg(not(unix))]
pub fn stop_child_process_group(
    child: &mut Child,
    _pgid: u32,
    _grace: Duration,
) -> (bool, Option<ExitStatus>) {
    let _ = child.kill();
    (true, child.wait().ok())
}

/// Terminates ONLY the process group `pgid` (SIGTERM, wait up to `grace`, then SIGKILL)
/// for detached/adopted process groups where no `Child` handle is held.
///
/// Safe to repeat on an already-ended process group. Never kills by process name.
/// Returns `true` if no process remains in the group.
#[cfg(unix)]
pub fn stop_process_group(pgid: u32, grace: Duration) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGTERM: i32 = 15;
    const SIGKILL: i32 = 9;

    if pgid == 0 || pgid > i32::MAX as u32 {
        return true;
    }
    reap_process_group_nonblocking(pgid);
    if !is_process_group_alive(pgid) {
        return true;
    }

    let neg_pgid = -(pgid as i32);
    // SAFETY: Sends SIGTERM exclusively to our own spawned process group `-pgid`.
    unsafe {
        let _ = kill(neg_pgid, SIGTERM);
    }

    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        reap_process_group_nonblocking(pgid);
        if !is_process_group_alive(pgid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    // SAFETY: Escalates to SIGKILL on our own spawned process group `-pgid` after grace period.
    unsafe {
        let _ = kill(neg_pgid, SIGKILL);
    }

    let kill_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < kill_deadline {
        reap_process_group_nonblocking(pgid);
        if !is_process_group_alive(pgid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    reap_process_group_nonblocking(pgid);
    !is_process_group_alive(pgid)
}

#[cfg(not(unix))]
pub fn stop_process_group(_pgid: u32, _grace: Duration) -> bool {
    true
}

/// Drains `reader` completely to EOF, retaining at most `max_bytes` in memory so a noisy
/// child process can never deadlock on a full OS pipe buffer or cause unbounded allocation.
pub(crate) fn read_bounded_to_eof<R: Read>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    let mut captured = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if captured.len() < max_bytes {
                    let take = (max_bytes - captured.len()).min(n);
                    captured.extend_from_slice(&buf[..take]);
                }
            }
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    captured
}

/// How long a tool may take to end by itself once its input is closed.
const LAST_WORDS: Duration = Duration::from_secs(5);

/// A tool that is spoken to in lines of JSON.
pub(crate) struct Talk<'a> {
    name: &'a str,
    stdin: ChildStdin,
    lines: mpsc::Receiver<Value>,
    timeout: Duration,
    deadline: Instant,
}

impl Talk<'_> {
    pub(crate) fn send(&mut self, message: &Value) -> Result<()> {
        let sent = writeln!(self.stdin, "{message}");
        sent.map_err(|e| AdapterError::ProbeFailed(format!("failed writing to {}: {e}", self.name)))
    }

    /// The next message that is the one; others are passed over.
    pub(crate) fn hear(&self, is_it: impl Fn(&Value) -> bool) -> Result<Value> {
        loop {
            let left = self.deadline.saturating_duration_since(Instant::now());
            let why = match self.lines.recv_timeout(left) {
                Ok(message) if is_it(&message) => return Ok(message),
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    format!("timed out after {:?}", self.timeout)
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => "gave no answer".to_string(),
            };
            return Err(AdapterError::ProbeFailed(format!("{} {why}", self.name)));
        }
    }
}

/// Starts a tool, talks with it, and lets it end. What it says in an error is added to ours.
pub(crate) fn talk_in_json(
    cmd: &mut Command,
    name: &str,
    timeout: Duration,
    grace: Duration,
    talk: impl FnOnce(&mut Talk) -> Result<Value>,
) -> Result<Value> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_in_process_group(cmd)
        .map_err(|e| AdapterError::ProbeFailed(format!("failed to spawn {name}: {e}")))?;
    let pgid = child.id();

    // Both are read at once, so that a noisy tool never waits for a full pipe.
    let stderr = child.stderr.take();
    let stderr = std::thread::spawn(move || {
        stderr
            .map(|p| read_bounded_to_eof(p, 64 * 1024))
            .unwrap_or_default()
    });
    let stdout = child.stdout.take();
    let (tell, lines) = mpsc::channel::<Value>();
    let stdout = std::thread::spawn(move || {
        let lines = stdout.map(|p| BufReader::new(p).lines());
        for line in lines.into_iter().flatten().map_while(|line| line.ok()) {
            if let Ok(message) = serde_json::from_str::<Value>(&line) {
                // Nobody listens any more once the answer is in; keep draining.
                let _ = tell.send(message);
            }
        }
    });

    let stdin = child.stdin.take();
    let answer = stdin
        .ok_or_else(|| AdapterError::ProbeFailed(format!("{name} has no stdin")))
        // `stdin` is closed at the end of this: that is how the tool is told to end.
        .and_then(|stdin| {
            talk(&mut Talk {
                name,
                stdin,
                lines,
                timeout,
                deadline: Instant::now() + timeout,
            })
        });
    // It may still have a renewed sign-in to save.
    if answer.is_ok() {
        let deadline = Instant::now() + LAST_WORDS;
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = stop_child_process_group(&mut child, pgid, grace);
    let _ = stdout.join();
    let said = stderr.join().unwrap_or_default();
    answer.map_err(|e| match String::from_utf8_lossy(&said).trim() {
        "" => e,
        said => AdapterError::ProbeFailed(format!("{e}: {said}")),
    })
}

/// Spawns `cmd` in its own process group, drains stdout and stderr concurrently with bounded
/// capture, and enforces `timeout`. The rest of its process group ends with it. On timeout, returns
/// `io::ErrorKind::TimedOut`.
pub fn run_command_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
    stop_grace: Duration,
) -> io::Result<Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = spawn_in_process_group(cmd)?;
    let pgid = child.id();

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_handle = std::thread::spawn(move || {
        stdout_pipe
            .map(|p| read_bounded_to_eof(p, MAX_PROBE_OUTPUT_BYTES))
            .unwrap_or_default()
    });
    let stderr_handle = std::thread::spawn(move || {
        stderr_pipe
            .map(|p| read_bounded_to_eof(p, MAX_PROBE_OUTPUT_BYTES))
            .unwrap_or_default()
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    match status {
        Some(st) => {
            // A program that it left behind would hold the output open, and the limit would not hold.
            let _ = stop_child_process_group(&mut child, pgid, stop_grace);
            let stdout = stdout_handle.join().unwrap_or_default();
            let stderr = stderr_handle.join().unwrap_or_default();
            Ok(Output {
                status: st,
                stdout,
                stderr,
            })
        }
        None => {
            let _ = stop_child_process_group(&mut child, pgid, stop_grace);
            let _ = stdout_handle.join();
            let _ = stderr_handle.join();
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("subprocess timed out after {}ms", timeout.as_millis()),
            ))
        }
    }
}

/// Extracts POSIX signal number from an `ExitStatus` when killed by a signal.
#[cfg(unix)]
pub fn exit_status_signal(status: &std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

#[cfg(not(unix))]
pub fn exit_status_signal(_status: &std::process::ExitStatus) -> Option<i32> {
    None
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_group_of_programs_that_have_ended_is_not_alive() {
        let mut child = spawn_in_process_group(Command::new("/bin/sleep").arg("60")).unwrap();
        assert!(is_process_group_alive(child.id()));
        child.kill().unwrap();
        // Nobody has asked how it ended yet, so its number is still there.
        let start = Instant::now();
        while is_process_group_alive(child.id()) {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(crate::proc::stat(child.id()).is_some_and(|s| s.has_ended));
        child.wait().unwrap();
    }
}
