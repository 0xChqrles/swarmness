//! The seven-operation `Adapter` trait (`06-adapters.md` §2), pure outcome classifier
//! (`06-adapters.md` §3.2), and process-group helpers.

use std::io;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::error::Result;
use crate::types::{
    EndClass, LegStartSpec, LimitWhat, NormalEventKind, ParsedStream, PreflightOutcome,
    QuotaProbeRow, SessionHandle, StopReason,
};

/// Runner-supplied context for `Adapter::classify()` (`06-adapters.md` §2.7).
#[derive(Debug, Clone, Default)]
pub struct ClassifyContext {
    /// True ONLY when `result.json` validates AND the commit it names exists (D31).
    pub artifact_valid: bool,
    /// True when the runner accepted `done` with `state: waiting` (needs no `result.json`).
    pub parked_waiting: bool,
    /// Optional pre-fetched quota probe (used for pure replay tests). When `None` and the
    /// stream leaves quota vs throttle undecided, `Adapter::classify` invokes `probe_quota()`.
    pub quota_probe: Option<Vec<QuotaProbeRow>>,
}

/// The uniform contract every vendor adapter implements (`06-adapters.md` §2).
pub trait Adapter: Send + Sync {
    /// Short provider/tool name (`"claude"`, `"codex"`, `"agy"`).
    fn tool_name(&self) -> &str;

    /// Checks binary presence, version/hash pin, doctor record, API-key absence,
    /// overflow attestation, sign-in, and quarantine status. Makes no model call.
    fn preflight(&self) -> PreflightOutcome;

    /// Reads current usage per plan window without starting a conversation where supported.
    fn probe_quota(&self) -> Result<Vec<QuotaProbeRow>>;

    /// Runs `preflight`, builds the allow-listed env, spawns the binary in its own process
    /// group with raw stdout/stderr audit files, and returns a handle immediately.
    fn start(&self, leg: &LegStartSpec) -> Result<SessionHandle>;

    /// Reads the raw vendor audit files for `handle` and returns the normalised stream.
    fn events(&self, handle: &SessionHandle) -> Result<ParsedStream>;

    /// Continues the same vendor session inside one leg only (e.g. `NO_ARTIFACT` continuation
    /// or resuming a parked leg).
    fn resume(&self, handle: &SessionHandle, msg: &str) -> Result<SessionHandle>;

    /// Terminates the entire process group of `handle` (SIGTERM then SIGKILL) and records
    /// `reason` on `handle.stopped_by_harness`. Safe to repeat.
    fn stop(&self, handle: &mut SessionHandle, reason: StopReason) -> Result<()>;

    /// Non-blocking check whether the session process has exited, reaping it and updating
    /// `handle.exit_code` / `handle.signal` when tracked. Returns `Ok(true)` when exited.
    fn try_wait(&self, handle: &mut SessionHandle) -> Result<bool> {
        Ok(!is_process_group_alive(handle.pgid))
    }

    /// Classifies how a finished session ended into one of the ten `EndClass` variants.
    fn classify(&self, handle: &SessionHandle, ctx: &ClassifyContext) -> Result<EndClass>;
}

/// Pure inputs to `classify_pure()` (`06-adapters.md` §2.7 & §3.2).
#[derive(Debug, Clone)]
pub struct ClassifyInput {
    pub parsed: ParsedStream,
    pub stderr: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stopped_by_harness: Option<StopReason>,
    pub artifact_valid: bool,
    pub parked_waiting: bool,
    pub quota_probe: Option<Vec<QuotaProbeRow>>,
    /// Input-token threshold separating `CONTEXT` from `THROTTLE` on a bare 429 with quota left.
    pub context_limit_tokens: Option<u64>,
}

/// Determines whether a parsed stream contains an undecided bare-429 (`LimitWhat::Unknown`)
/// that requires a fresh `probe_quota()` to distinguish `QUOTA`, `CONTEXT`, and `THROTTLE`.
pub fn needs_quota_probe(parsed: &ParsedStream) -> bool {
    let has_explicit_quota = parsed.events.iter().any(|e| {
        matches!(
            e.kind,
            NormalEventKind::Limit {
                what: LimitWhat::Quota,
                ..
            }
        )
    });
    if has_explicit_quota {
        return false;
    }
    parsed.events.iter().any(|e| {
        matches!(
            e.kind,
            NormalEventKind::Limit {
                what: LimitWhat::Unknown,
                ..
            }
        )
    })
}

/// Threshold at or above which a window is treated as exhausted (`used_fraction >= 0.995`).
const QUOTA_EXHAUSTED_THRESHOLD: f64 = 0.995;

/// Pure deterministic outcome classifier following `06-adapters.md` §3.2 exact rule order:
///
/// 1. `AUTH`
/// 2. `DENIED` (outranks `OK`)
/// 3. `OK` (valid artifact + commit, parked leg, or harness stop for ceiling/verdict/owner/limit)
/// 4. `QUOTA`
/// 5. `CONTEXT`
/// 6. `THROTTLE`
/// 7. `REFUSED`
/// 8. `HUNG`
/// 9. `NO_ARTIFACT`
/// 10. `ERROR`
pub fn classify_pure(input: &ClassifyInput) -> EndClass {
    // 1. AUTH
    if input.parsed.auth_error.is_some() || stderr_indicates_auth(&input.stderr) {
        return EndClass::Auth;
    }

    // 2. DENIED (outranks OK per spec 06 §3.2)
    let any_denied = input
        .parsed
        .events
        .iter()
        .any(|ev| matches!(ev.kind, NormalEventKind::Tool { denied: true, .. }));
    if any_denied {
        return EndClass::Denied;
    }

    // 3. OK (artifact_valid + commit, parked waiting, or intentional harness stop other than Hung)
    let harness_non_hung_stop = matches!(
        input.stopped_by_harness,
        Some(StopReason::Ceiling | StopReason::Verdict | StopReason::OwnerStop | StopReason::Limit)
    );
    if input.artifact_valid || input.parked_waiting || harness_non_hung_stop {
        return EndClass::Ok;
    }

    // Gather limit events from the stream.
    let mut explicit_quota: Option<Option<DateTime<Utc>>> = None;
    let mut has_explicit_throttle = false;
    let mut has_unknown_limit = false;

    for ev in &input.parsed.events {
        if let NormalEventKind::Limit {
            what, resets_at, ..
        } = &ev.kind
        {
            match what {
                LimitWhat::Quota => {
                    // Keep the first authoritative known reset timestamp (e.g. structured
                    // `system/api_retry` Unix epoch) rather than letting a trailing wall-clock
                    // text fallback overwrite it (`06-adapters.md` §4.1–§4.2).
                    if !matches!(explicit_quota, Some(Some(_))) {
                        explicit_quota = Some(*resets_at);
                    }
                }
                LimitWhat::Throttle => has_explicit_throttle = true,
                LimitWhat::Unknown => has_unknown_limit = true,
            }
        }
    }

    // 4. QUOTA (explicit quota limit event)
    if let Some(resets_at) = explicit_quota {
        return EndClass::Quota(resets_at);
    }

    // 4/5/6 resolution for bare 429 / LimitWhat::Unknown using quota_probe + last usage.
    if has_unknown_limit {
        match &input.quota_probe {
            None => {
                // Probe unavailable / undecided -> cautious reading QUOTA(None).
                return EndClass::Quota(None);
            }
            Some(rows) if rows.is_empty() => {
                return EndClass::Quota(None);
            }
            Some(rows) => {
                // Any window exhausted -> QUOTA(resets_at).
                if let Some(exhausted) = rows.iter().find(|r| {
                    r.used_fraction
                        .is_some_and(|u| u >= QUOTA_EXHAUSTED_THRESHOLD)
                }) {
                    return EndClass::Quota(exhausted.resets_at);
                }
                // Any window with unknown used_fraction -> cautious reading QUOTA(None).
                if rows.iter().any(|r| r.used_fraction.is_none()) {
                    return EndClass::Quota(None);
                }
                // Quota is confirmed left on every window! Distinguish CONTEXT vs THROTTLE.
                if let Some(limit_tokens) = input.context_limit_tokens {
                    if input.parsed.effective_input_tokens() > limit_tokens {
                        return EndClass::Context;
                    }
                }
                return EndClass::Throttle;
            }
        }
    }

    // 5. CONTEXT (explicit vendor context-too-large signal)
    if input.parsed.context_error.is_some() {
        return EndClass::Context;
    }

    // 6. THROTTLE (explicit throttle signal)
    if has_explicit_throttle {
        return EndClass::Throttle;
    }

    // 7. REFUSED (model safeguard refusal)
    if input.parsed.refused_error.is_some() {
        return EndClass::Refused;
    }

    // 8. HUNG (stopped by runner for silence)
    if input.stopped_by_harness == Some(StopReason::Hung) {
        return EndClass::Hung;
    }

    // 9. NO_ARTIFACT (tool reported a clean end, but artifact is missing/invalid)
    // D31: is_error == true is NEVER a clean end, regardless of exit_code or subtype!
    let end_event = input
        .parsed
        .events
        .iter()
        .rev()
        .find_map(|ev| match &ev.kind {
            NormalEventKind::End {
                exit_code,
                signal,
                reported,
                is_error,
            } => Some((*exit_code, *signal, reported.as_deref(), *is_error)),
            _ => None,
        });

    let is_clean_end = match end_event {
        Some((ev_code, ev_sig, _reported, is_error)) => {
            if is_error {
                false
            } else {
                let effective_code = ev_code.or(input.exit_code);
                let effective_sig = ev_sig.or(input.signal);
                effective_sig.is_none() && effective_code == Some(0)
            }
        }
        None => input.signal.is_none() && input.exit_code == Some(0),
    };

    if is_clean_end {
        return EndClass::NoArtifact;
    }

    // 10. ERROR
    EndClass::Error
}

fn stderr_indicates_auth(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("not logged in")
        || lower.contains("please run /login")
        || lower.contains("oauth token expired")
        || lower.contains("authentication_error")
        || lower.contains("authentication failed")
        || lower.contains("sign-in expired")
        || lower.contains("session token revoked")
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
        true
    } else {
        // EPERM (1) means a process in the group exists.
        io::Error::last_os_error().raw_os_error() == Some(1)
    }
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

/// Terminates ONLY the process group `pgid` (SIGTERM, wait up to `grace`, then SIGKILL).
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
