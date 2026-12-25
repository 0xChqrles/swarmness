//! Host fault detection and recovery: clock jumps, network cuts, lost-job reconciliation,
//! and disk watermark cleanup (M1-09, 01-architecture.md §4.1 & §7.2, 02-data-model.md §6,
//! 09-owner-controls.md §4 & §6.1, M1-T01n, M1-T01p, M1-T01t).

use crate::alerts::{AlertCode, AlertDispatcher, AlertSink};
use crate::bench::{BenchService, ReconcileReport};
use crate::common::{remove_tree_force, BenchError, Result};
use crate::eval_agent::EvalAgent;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use hx_core::Ledger;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(not(any(
    target_os = "macos",
    all(target_os = "linux", target_pointer_width = "64")
)))]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Injectable host clock providing both wall-clock UTC time and monotonic elapsed duration.
pub trait HostClock: Send + Sync {
    fn wall_now(&self) -> DateTime<Utc>;
    fn monotonic_now(&self) -> Duration;
}

/// Real OS host clock backed by `Utc::now()` and `std::time::Instant`.
pub struct SystemHostClock {
    origin: Instant,
}

impl SystemHostClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemHostClock {
    fn default() -> Self {
        Self::new()
    }
}

impl HostClock for SystemHostClock {
    fn wall_now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn monotonic_now(&self) -> Duration {
        self.origin.elapsed()
    }
}

/// Deterministic injectable clock for host-fault tests (M1-T01n).
pub struct FakeHostClock {
    inner: Mutex<(DateTime<Utc>, Duration)>,
}

impl FakeHostClock {
    pub fn new(start_wall: DateTime<Utc>) -> Self {
        Self {
            inner: Mutex::new((start_wall, Duration::ZERO)),
        }
    }

    /// Advance wall clock and monotonic clock together (normal passage of time).
    pub fn advance(&self, delta: Duration) {
        let mut guard = self.inner.lock().expect("lock fake clock");
        let chrono_delta =
            ChronoDuration::from_std(delta).unwrap_or_else(|_| ChronoDuration::seconds(0));
        guard.0 += chrono_delta;
        guard.1 += delta;
    }

    /// Jump wall clock independently of monotonic clock (simulating host sleep or NTP step).
    pub fn jump_wall(&self, wall_delta: ChronoDuration) {
        let mut guard = self.inner.lock().expect("lock fake clock");
        guard.0 += wall_delta;
    }

    /// Advance wall clock and monotonic clock by different amounts.
    pub fn advance_split(&self, wall_delta: ChronoDuration, mono_delta: Duration) {
        let mut guard = self.inner.lock().expect("lock fake clock");
        guard.0 += wall_delta;
        guard.1 += mono_delta;
    }
}

impl HostClock for FakeHostClock {
    fn wall_now(&self) -> DateTime<Utc> {
        self.inner.lock().expect("lock fake clock").0
    }

    fn monotonic_now(&self) -> Duration {
        self.inner.lock().expect("lock fake clock").1
    }
}

/// Configuration for clock-jump detection (01-architecture.md §4.1, M1-T01n).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ClockJumpConfig {
    /// Minimum divergence in seconds between wall-clock delta and monotonic delta to declare a jump.
    pub jump_threshold_secs: i64,
    /// Minimum jump magnitude (seconds) that triggers an `offline_long` alert.
    pub long_offline_secs: i64,
}

impl Default for ClockJumpConfig {
    fn default() -> Self {
        Self {
            jump_threshold_secs: 30,
            long_offline_secs: 300,
        }
    }
}

/// Recorded clock-jump incident.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockJumpIncident {
    pub jump_seconds: i64,
    pub cause: String,
    pub suspend_leases: bool,
    pub suppress_hung_checks: bool,
    pub reconcile_required: bool,
    pub offline_long: bool,
}

/// Compares wall-clock delta against monotonic delta on every supervisor loop pass
/// (01-architecture.md §4.1, 09-owner-controls.md §4, M1-T01n).
pub struct ClockJumpDetector {
    config: ClockJumpConfig,
    last_wall: DateTime<Utc>,
    last_mono: Duration,
    leases_suspended: bool,
    reconcile_pending: bool,
}

impl ClockJumpDetector {
    pub fn new(config: ClockJumpConfig, clock: &dyn HostClock) -> Self {
        Self {
            config,
            last_wall: clock.wall_now(),
            last_mono: clock.monotonic_now(),
            leases_suspended: false,
            reconcile_pending: false,
        }
    }

    /// Poll the clock on one supervisor pass.
    ///
    /// If `|wall_delta - mono_delta| >= jump_threshold_secs`, suspends leases, suppresses hung
    /// detection, flags reconciliation as required, and appends `clock.jumped` to the ledger.
    pub fn poll(
        &mut self,
        clock: &dyn HostClock,
        ledger: Option<&mut Ledger>,
    ) -> Result<Option<ClockJumpIncident>> {
        let now_wall = clock.wall_now();
        let now_mono = clock.monotonic_now();

        let wall_delta_s = (now_wall - self.last_wall).num_seconds();
        let mono_delta_s = now_mono.saturating_sub(self.last_mono).as_secs() as i64;
        let diff_s = wall_delta_s - mono_delta_s;

        self.last_wall = now_wall;
        self.last_mono = now_mono;

        if diff_s.abs() < self.config.jump_threshold_secs {
            return Ok(None);
        }

        let cause = if diff_s > 0 {
            "host_sleep".to_string()
        } else {
            "clock_step".to_string()
        };
        let offline_long = diff_s.abs() >= self.config.long_offline_secs;

        self.leases_suspended = true;
        self.reconcile_pending = true;

        if let Some(ledger) = ledger {
            ledger.append(
                "clock.jumped",
                "supervisor",
                json!({
                    "seconds": diff_s,
                    "cause": cause,
                }),
            )?;
        }

        Ok(Some(ClockJumpIncident {
            jump_seconds: diff_s,
            cause,
            suspend_leases: true,
            suppress_hung_checks: true,
            reconcile_required: true,
            offline_long,
        }))
    }

    pub fn leases_suspended(&self) -> bool {
        self.leases_suspended
    }

    pub fn reconcile_pending(&self) -> bool {
        self.reconcile_pending
    }

    /// Lift lease suspension only after supervisor reconciliation and quota probe succeed.
    pub fn mark_reconciled(&mut self) {
        self.leases_suspended = false;
        self.reconcile_pending = false;
    }
}

/// Injectable network connectivity probe (M1-T01n).
pub trait NetworkProbe: Send + Sync {
    fn is_online(&self) -> bool;
}

/// Deterministic network probe for tests.
pub struct FakeNetworkProbe {
    online: AtomicBool,
}

impl FakeNetworkProbe {
    pub fn new(online: bool) -> Self {
        Self {
            online: AtomicBool::new(online),
        }
    }

    pub fn set_online(&self, online: bool) {
        self.online.store(online, Ordering::SeqCst);
    }
}

impl NetworkProbe for FakeNetworkProbe {
    fn is_online(&self) -> bool {
        self.online.load(Ordering::SeqCst)
    }
}

/// State of network connectivity as observed by the supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkState {
    Online,
    Offline { since: DateTime<Utc> },
    Reconciling { offline_secs: i64 },
}

/// Result of one network monitor poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkPollResult {
    pub state: NetworkState,
    pub leases_suspended: bool,
    pub suppress_hung_checks: bool,
    pub reconcile_required: bool,
    pub offline_long: bool,
}

/// Monitors network reachability and suspends leases / hung checks across network cuts (M1-T01n).
pub struct NetworkMonitor {
    long_offline_secs: i64,
    state: NetworkState,
}

impl NetworkMonitor {
    pub fn new(long_offline_secs: i64) -> Self {
        Self {
            long_offline_secs,
            state: NetworkState::Online,
        }
    }

    pub fn state(&self) -> &NetworkState {
        &self.state
    }

    pub fn leases_suspended(&self) -> bool {
        !matches!(self.state, NetworkState::Online)
    }

    pub fn reconcile_required(&self) -> bool {
        matches!(self.state, NetworkState::Reconciling { .. })
    }

    pub fn poll(&mut self, probe: &dyn NetworkProbe, now: DateTime<Utc>) -> NetworkPollResult {
        let online = probe.is_online();
        match self.state {
            NetworkState::Online => {
                if !online {
                    self.state = NetworkState::Offline { since: now };
                    NetworkPollResult {
                        state: self.state.clone(),
                        leases_suspended: true,
                        suppress_hung_checks: true,
                        reconcile_required: false,
                        offline_long: false,
                    }
                } else {
                    NetworkPollResult {
                        state: NetworkState::Online,
                        leases_suspended: false,
                        suppress_hung_checks: false,
                        reconcile_required: false,
                        offline_long: false,
                    }
                }
            }
            NetworkState::Offline { since } => {
                let offline_secs = (now - since).num_seconds().max(0);
                let offline_long = offline_secs >= self.long_offline_secs;
                if online {
                    self.state = NetworkState::Reconciling { offline_secs };
                    NetworkPollResult {
                        state: self.state.clone(),
                        leases_suspended: true,
                        suppress_hung_checks: true,
                        reconcile_required: true,
                        offline_long,
                    }
                } else {
                    NetworkPollResult {
                        state: self.state.clone(),
                        leases_suspended: true,
                        suppress_hung_checks: true,
                        reconcile_required: false,
                        offline_long,
                    }
                }
            }
            NetworkState::Reconciling { offline_secs } => {
                if !online {
                    self.state = NetworkState::Offline { since: now };
                    NetworkPollResult {
                        state: self.state.clone(),
                        leases_suspended: true,
                        suppress_hung_checks: true,
                        reconcile_required: false,
                        offline_long: offline_secs >= self.long_offline_secs,
                    }
                } else {
                    NetworkPollResult {
                        state: self.state.clone(),
                        leases_suspended: true,
                        suppress_hung_checks: true,
                        reconcile_required: true,
                        offline_long: offline_secs >= self.long_offline_secs,
                    }
                }
            }
        }
    }

    /// Complete reconciliation after network recovery and resume normal lease checks.
    pub fn complete_reconcile(&mut self) {
        if matches!(self.state, NetworkState::Reconciling { .. }) {
            self.state = NetworkState::Online;
        }
    }
}

/// Combined coordinator for clock-jump and network-cut host faults (M1-T01n, M1-T01p).
pub struct HostFaultCoordinator {
    pub clock_detector: ClockJumpDetector,
    pub network_monitor: NetworkMonitor,
}

/// Summary of one host-fault poll pass.
#[derive(Debug, Clone)]
pub struct HostFaultPoll {
    pub clock_jump: Option<ClockJumpIncident>,
    pub network: NetworkPollResult,
    pub leases_suspended: bool,
    pub suppress_hung_checks: bool,
    pub reconcile_required: bool,
}

impl HostFaultCoordinator {
    pub fn new(config: ClockJumpConfig, clock: &dyn HostClock) -> Self {
        Self {
            clock_detector: ClockJumpDetector::new(config, clock),
            network_monitor: NetworkMonitor::new(config.long_offline_secs),
        }
    }

    /// Poll clock & network, append `clock.jumped` if detected, and emit `offline_long` alert if needed.
    pub fn poll<S: AlertSink>(
        &mut self,
        clock: &dyn HostClock,
        net_probe: &dyn NetworkProbe,
        mut ledger: Option<&mut Ledger>,
        alerts: Option<&mut AlertDispatcher<S>>,
    ) -> Result<HostFaultPoll> {
        let now = clock.wall_now();
        let clock_jump = self.clock_detector.poll(clock, ledger.as_deref_mut())?;
        let network = self.network_monitor.poll(net_probe, now);

        let offline_long =
            clock_jump.as_ref().is_some_and(|j| j.offline_long) || network.offline_long;
        if offline_long {
            if let Some(alerts) = alerts {
                alerts.emit(AlertCode::OfflineLong, None, now, ledger)?;
            }
        }

        let leases_suspended =
            self.clock_detector.leases_suspended() || self.network_monitor.leases_suspended();
        let reconcile_required =
            self.clock_detector.reconcile_pending() || self.network_monitor.reconcile_required();

        Ok(HostFaultPoll {
            clock_jump,
            network,
            leases_suspended,
            suppress_hung_checks: leases_suspended,
            reconcile_required,
        })
    }

    /// Returns whether new legs / hung-leg evictions are suspended due to a clock jump or network cut.
    pub fn leases_suspended(&self) -> bool {
        self.clock_detector.leases_suspended() || self.network_monitor.leases_suspended()
    }

    /// Returns true ONLY if a leg should be marked `HUNG`.
    ///
    /// Never marks a leg hung while leases are suspended from a clock jump or network cut (M1-T01n).
    pub fn should_mark_leg_hung(&self, silent_for: Duration, hung_timeout: Duration) -> bool {
        if self.leases_suspended() {
            return false;
        }
        silent_for >= hung_timeout
    }

    /// Reconcile evaluator jobs (adopting running, collecting finished, resubmitting absent jobs
    /// once from pinned binaries — M1-T01p) and lift lease suspension once quota has been probed.
    pub fn reconcile_after_fault<S: AlertSink>(
        &mut self,
        bench: &mut BenchService,
        eval_agent: &EvalAgent,
        quota_probed: bool,
        alerts: Option<&mut AlertDispatcher<S>>,
    ) -> Result<ReconcileReport> {
        let report = bench.reconcile(eval_agent)?;
        if quota_probed && !matches!(self.network_monitor.state(), NetworkState::Offline { .. }) {
            self.clock_detector.mark_reconciled();
            self.network_monitor.complete_reconcile();
            if let Some(alerts) = alerts {
                alerts.resolve(AlertCode::OfflineLong, None);
            }
        }
        Ok(report)
    }
}

/// Disk capacity snapshot for watermark checks (M1-T01t).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskUsage {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

impl DiskUsage {
    pub fn used_bytes(self) -> u64 {
        self.total_bytes.saturating_sub(self.available_bytes)
    }

    pub fn used_fraction(self) -> f64 {
        if self.total_bytes == 0 {
            1.0
        } else {
            (self.used_bytes() as f64) / (self.total_bytes as f64)
        }
    }
}

/// Injectable disk usage probe (M1-T01t).
pub trait DiskSpaceProbe: Send + Sync {
    fn usage(&self, path: &Path) -> Result<DiskUsage>;
}

/// Portable OS disk probe using POSIX `statvfs` (with safe `df -Pk` fallback on non-Unix).
pub struct SystemDiskSpaceProbe;

#[cfg(target_os = "macos")]
fn statvfs_usage(path: &Path) -> Result<DiskUsage> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    #[repr(C)]
    struct Statvfs {
        f_bsize: std::ffi::c_ulong,
        f_frsize: std::ffi::c_ulong,
        f_blocks: u32,
        f_bfree: u32,
        f_bavail: u32,
        f_files: u32,
        f_ffree: u32,
        f_favail: u32,
        f_fsid: std::ffi::c_ulong,
        f_flag: std::ffi::c_ulong,
        f_namemax: std::ffi::c_ulong,
    }

    extern "C" {
        fn statvfs(path: *const std::ffi::c_char, buf: *mut Statvfs) -> std::ffi::c_int;
    }

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| BenchError::Io(std::io::Error::other("path contains interior NUL byte")))?;
    let mut buf = std::mem::MaybeUninit::<Statvfs>::zeroed();
    let rc = unsafe { statvfs(c_path.as_ptr(), buf.as_mut_ptr()) };
    if rc != 0 {
        return Err(BenchError::Io(std::io::Error::last_os_error()));
    }
    let st = unsafe { buf.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    let unit = if st.f_frsize > 0 {
        st.f_frsize as u64
    } else {
        st.f_bsize as u64
    };
    Ok(DiskUsage {
        total_bytes: u64::from(st.f_blocks).saturating_mul(unit),
        available_bytes: u64::from(st.f_bavail).saturating_mul(unit),
    })
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn statvfs_usage(path: &Path) -> Result<DiskUsage> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    #[repr(C)]
    struct Statvfs {
        f_bsize: std::ffi::c_ulong,
        f_frsize: std::ffi::c_ulong,
        f_blocks: u64,
        f_bfree: u64,
        f_bavail: u64,
        f_files: u64,
        f_ffree: u64,
        f_favail: u64,
        f_fsid: std::ffi::c_ulong,
        f_flag: std::ffi::c_ulong,
        f_namemax: std::ffi::c_ulong,
        __f_spare: [std::ffi::c_int; 6],
    }

    extern "C" {
        fn statvfs(path: *const std::ffi::c_char, buf: *mut Statvfs) -> std::ffi::c_int;
    }

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| BenchError::Io(std::io::Error::other("path contains interior NUL byte")))?;
    let mut buf = std::mem::MaybeUninit::<Statvfs>::zeroed();
    let rc = unsafe { statvfs(c_path.as_ptr(), buf.as_mut_ptr()) };
    if rc != 0 {
        return Err(BenchError::Io(std::io::Error::last_os_error()));
    }
    let st = unsafe { buf.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    let unit = if st.f_frsize > 0 {
        st.f_frsize as u64
    } else {
        st.f_bsize as u64
    };
    Ok(DiskUsage {
        total_bytes: st.f_blocks.saturating_mul(unit),
        available_bytes: st.f_bavail.saturating_mul(unit),
    })
}

#[cfg(not(any(
    target_os = "macos",
    all(target_os = "linux", target_pointer_width = "64")
)))]
fn statvfs_usage(path: &Path) -> Result<DiskUsage> {
    let out = Command::new("df")
        .arg("-Pk")
        .arg("--")
        .arg(path)
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(BenchError::Io(std::io::Error::other(format!(
            "df -Pk failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    // Join all data lines after the header to tolerate wrapped lines and spaces in filesystem/mount names:
    // locate the `<total_kb> <used_kb> <avail_kb> <pct%>` tuple robustly.
    let tokens: Vec<&str> = stdout
        .lines()
        .skip(1)
        .flat_map(str::split_whitespace)
        .collect();
    for i in 0..tokens.len().saturating_sub(3) {
        if tokens[i + 3].ends_with('%') {
            if let (Ok(total_kb), Ok(_used_kb), Ok(avail_kb)) = (
                tokens[i].parse::<u64>(),
                tokens[i + 1].parse::<u64>(),
                tokens[i + 2].parse::<u64>(),
            ) {
                return Ok(DiskUsage {
                    total_bytes: total_kb.saturating_mul(1024),
                    available_bytes: avail_kb.saturating_mul(1024),
                });
            }
        }
    }
    Err(BenchError::Io(std::io::Error::other(
        "unexpected df -Pk output",
    )))
}

impl DiskSpaceProbe for SystemDiskSpaceProbe {
    fn usage(&self, path: &Path) -> Result<DiskUsage> {
        statvfs_usage(path)
    }
}

/// Simulated small-volume probe that measures real file bytes inside `volume_root` against a fixed
/// capacity (M1-T01t small test volume without requiring root mount privileges).
pub struct DirQuotaDiskProbe {
    volume_root: PathBuf,
    capacity_bytes: u64,
}

impl DirQuotaDiskProbe {
    pub fn new(volume_root: impl Into<PathBuf>, capacity_bytes: u64) -> Self {
        Self {
            volume_root: volume_root.into(),
            capacity_bytes,
        }
    }
}

impl DiskSpaceProbe for DirQuotaDiskProbe {
    fn usage(&self, _path: &Path) -> Result<DiskUsage> {
        let used = dir_size_bytes(&self.volume_root)?;
        Ok(DiskUsage {
            total_bytes: self.capacity_bytes,
            available_bytes: self.capacity_bytes.saturating_sub(used),
        })
    }
}

/// Disk watermark configuration (01-architecture.md §7.2, M1-T01t).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DiskWatermarkConfig {
    /// Used-fraction threshold above which new legs are refused and cleanup begins (default 0.85).
    pub high_watermark: f64,
    /// Target used-fraction to reach during cleanup (default 0.75).
    pub low_watermark: f64,
}

impl Default for DiskWatermarkConfig {
    fn default() -> Self {
        Self {
            high_watermark: 0.85,
            low_watermark: 0.75,
        }
    }
}

/// Summary of a disk watermark check & cleanup pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskCleanupReport {
    pub initial_used_fraction: f64,
    pub final_used_fraction: f64,
    pub triggered: bool,
    pub allow_new_legs: bool,
    pub deleted_clones: Vec<String>,
    pub dropped_blobs: Vec<String>,
    pub bytes_freed: u64,
    pub alert_emitted: bool,
}

/// Disk watermark checker & cleaner (M1-09, M1-T01t, 01-architecture.md §7.2, 02-data-model.md §6).
///
/// Cleanup order:
/// 1. Closed/lost leg clones (`$HX_WORK/legs/<leg-id>/`), oldest first. Running/waiting clones are NEVER deleted.
/// 2. Oldest `raw_stream` blobs ONLY, recording a `blob.dropped` event for every deleted blob.
/// 3. Evidence (`trial`, `verdict`, `brief`, `result`, `normal_stream`, `patch`, `job.raw`) is NEVER deleted.
pub struct DiskWatermarkManager {
    config: DiskWatermarkConfig,
}

impl DiskWatermarkManager {
    pub fn new(config: DiskWatermarkConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> DiskWatermarkConfig {
        self.config
    }

    /// Check disk usage at `volume_path` and run cleanup if above `high_watermark`.
    pub fn check_and_cleanup<S: AlertSink>(
        &self,
        volume_path: &Path,
        work_legs_dir: &Path,
        ledger: &mut Ledger,
        probe: &dyn DiskSpaceProbe,
        alerts: &mut AlertDispatcher<S>,
        now: DateTime<Utc>,
    ) -> Result<DiskCleanupReport> {
        let initial = probe.usage(volume_path)?;
        let initial_frac = initial.used_fraction();
        if initial_frac < self.config.high_watermark {
            alerts.resolve(AlertCode::DiskLow, None);
            return Ok(DiskCleanupReport {
                initial_used_fraction: initial_frac,
                final_used_fraction: initial_frac,
                triggered: false,
                allow_new_legs: true,
                deleted_clones: Vec::new(),
                dropped_blobs: Vec::new(),
                bytes_freed: 0,
                alert_emitted: false,
            });
        }

        let mut deleted_clones = Vec::new();
        let mut dropped_blobs = Vec::new();
        let mut bytes_freed = 0u64;

        // Step 1: Delete closed/lost leg clones FIRST (oldest ended first) BEFORE appending
        // `alert.sent` to the ledger so an ENOSPC disk does not deadlock before reclaiming space!
        let closed_legs = query_closed_legs_oldest_first(ledger)?;
        for leg_id in closed_legs {
            let current = probe.usage(volume_path)?;
            if current.used_fraction() <= self.config.low_watermark {
                break;
            }
            let clone_path = work_legs_dir.join(&leg_id);
            if clone_path.exists() {
                let sz = dir_size_bytes(&clone_path)?;
                remove_tree_force(&clone_path)?;
                bytes_freed = bytes_freed.saturating_add(sz);
                deleted_clones.push(leg_id);
            }
        }

        // Above watermark: emit `disk_low` alert after reclaiming closed clone space.
        let alert_outcome = alerts.emit(AlertCode::DiskLow, None, now, Some(ledger))?;
        let alert_emitted = !matches!(
            alert_outcome,
            crate::alerts::AlertDispatchOutcome::Deduplicated
        );

        // Step 2: If still above target watermark, delete oldest `raw_stream` blobs ONLY.
        let after_clones = probe.usage(volume_path)?;
        if after_clones.used_fraction() > self.config.low_watermark {
            let protected = collect_protected_evidence_hashes(ledger)?;
            let already_dropped = collect_dropped_blob_hashes(ledger)?;
            let candidate_raw_blobs = query_raw_stream_blobs_oldest_first(ledger)?;

            for hash in candidate_raw_blobs {
                let current = probe.usage(volume_path)?;
                if current.used_fraction() <= self.config.low_watermark {
                    break;
                }
                if protected.contains(&hash) || already_dropped.contains(&hash) {
                    continue;
                }
                if !is_valid_sha256_hex(&hash) {
                    continue;
                }
                let blob_path = ledger.blobs_dir().join(&hash[..2]).join(&hash);
                if !blob_path.exists() {
                    continue;
                }
                let sz = fs::symlink_metadata(&blob_path)?.len();

                // Append `blob.dropped` event FIRST (02-data-model.md §4 & §6).
                ledger.append(
                    "blob.dropped",
                    "supervisor",
                    json!({
                        "hash": hash,
                        "kind": "raw_stream",
                        "reason": "disk",
                    }),
                )?;

                #[cfg(unix)]
                let _ = fs::set_permissions(&blob_path, fs::Permissions::from_mode(0o644));
                fs::remove_file(&blob_path)?;

                bytes_freed = bytes_freed.saturating_add(sz);
                dropped_blobs.push(hash);
            }
        }

        let final_usage = probe.usage(volume_path)?;
        let final_frac = final_usage.used_fraction();
        let allow_new_legs = final_frac < self.config.high_watermark;

        Ok(DiskCleanupReport {
            initial_used_fraction: initial_frac,
            final_used_fraction: final_frac,
            triggered: true,
            allow_new_legs,
            deleted_clones,
            dropped_blobs,
            bytes_freed,
            alert_emitted,
        })
    }
}

fn query_closed_legs_oldest_first(ledger: &Ledger) -> Result<Vec<String>> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT id FROM leg \
             WHERE state IN ('closed', 'lost') \
             ORDER BY COALESCE(ended_at, started_at) ASC, id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(rows)
}

fn query_raw_stream_blobs_oldest_first(ledger: &Ledger) -> Result<Vec<String>> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT raw_hash FROM leg \
             WHERE raw_hash IS NOT NULL AND raw_hash <> '' \
             ORDER BY COALESCE(ended_at, started_at) ASC, id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(rows)
}

/// Collect every evidence blob hash that must NEVER be deleted by disk cleanup.
///
/// Covers all non-`raw_stream` blob columns across all SQLite tables (M0–M6) AND all
/// non-`leg.ended.raw` blob fields in `events.jsonl` (aligned with `hx_core::Ledger::verify`).
fn collect_protected_evidence_hashes(ledger: &Ledger) -> Result<BTreeSet<String>> {
    let mut protected = BTreeSet::new();
    let conn = ledger.connection();

    let queries = [
        "SELECT brief_hash FROM leg WHERE brief_hash IS NOT NULL",
        "SELECT result_hash FROM leg WHERE result_hash IS NOT NULL",
        "SELECT stream_hash FROM leg WHERE stream_hash IS NOT NULL",
        "SELECT log_hash FROM artifact WHERE log_hash IS NOT NULL",
        "SELECT raw_hash FROM job WHERE raw_hash IS NOT NULL",
        "SELECT telemetry_hash FROM trial WHERE telemetry_hash IS NOT NULL",
        "SELECT grades_hash FROM trial WHERE grades_hash IS NOT NULL",
        "SELECT body_hash FROM request WHERE body_hash IS NOT NULL",
        "SELECT note_hash FROM public_item WHERE note_hash IS NOT NULL",
        "SELECT patch_hash FROM piece WHERE patch_hash IS NOT NULL AND patch_hash <> ''",
        "SELECT export_report_hash FROM release WHERE export_report_hash IS NOT NULL",
        "SELECT charter FROM goal WHERE charter IS NOT NULL",
        "SELECT plan_hash FROM plan WHERE plan_hash IS NOT NULL",
        "SELECT lock_hash FROM judge WHERE lock_hash IS NOT NULL",
        "SELECT report_hash FROM judge WHERE report_hash IS NOT NULL",
        "SELECT set_hash FROM anchor_set WHERE set_hash IS NOT NULL",
        "SELECT notebook_hash FROM strategist_run WHERE notebook_hash IS NOT NULL",
        "SELECT digest_hash FROM strategist_run WHERE digest_hash IS NOT NULL",
        "SELECT transcript_hash FROM debrief WHERE transcript_hash IS NOT NULL",
    ];
    for sql in queries {
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            let h = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            if !h.is_empty() {
                protected.insert(h);
            }
        }
    }

    // Also protect every non-`raw_stream` blob hash referenced directly by events (pack config,
    // doctor evidence, repaired fragments, experiment blobs, judge.tested reports, etc.).
    for ev in ledger.all_events()? {
        let protected_fields: &[&str] = match ev.event_type.as_str() {
            "ledger.repaired" => &["fragment"],
            "supervisor.started" => &["settings"],
            "pack.loaded" => &["config"],
            "doctor.recorded" => &["evidence"],
            "leg.started" => &["brief"],
            "leg.ended" => &["result", "stream"], // intentionally excludes `raw` (`raw_stream`)
            "artifact.built" | "artifact.checked" => &["log"],
            "job.changed" => &["raw"],
            "trial.recorded" => &["telemetry", "grades"],
            "piece.changed" => &["patch"],
            "public.seen" => &["note"],
            "release.changed" => &["export_report"],
            "experiment.changed" => &["plan", "assignment", "result"],
            "charter.recorded" | "charter.changed" => &["charter"],
            "plan.recorded" => &["plan"],
            "judge.changed" => &["lock", "report"],
            "judge.tested" => &["report"],
            "strategist.noted" => &["notebook", "digest"],
            "debrief.recorded" => &["transcript"],
            _ => &[],
        };
        for &field in protected_fields {
            if let Some(s) = ev.data.get(field).and_then(|v| v.as_str()) {
                if is_valid_sha256_hex(s) {
                    protected.insert(s.to_string());
                }
            }
        }
    }

    Ok(protected)
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn collect_dropped_blob_hashes(ledger: &Ledger) -> Result<BTreeSet<String>> {
    let mut dropped = BTreeSet::new();
    for ev in ledger.all_events()? {
        if ev.event_type == "blob.dropped" {
            if let Some(h) = ev.data.get("hash").and_then(|v| v.as_str()) {
                dropped.insert(h.to_string());
            }
        }
    }
    Ok(dropped)
}

fn dir_size_bytes(root: &Path) -> Result<u64> {
    if !root.exists() {
        return Ok(0);
    }
    let meta = fs::symlink_metadata(root)?;
    if meta.is_file() {
        return Ok(meta.len());
    }
    if !meta.is_dir() {
        return Ok(0);
    }
    let mut total = 0u64;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let p = entry.path();
        let m = fs::symlink_metadata(&p)?;
        if m.file_type().is_symlink() {
            continue;
        }
        if m.is_dir() {
            total = total.saturating_add(dir_size_bytes(&p)?);
        } else if m.is_file() {
            total = total.saturating_add(m.len());
        }
    }
    Ok(total)
}
