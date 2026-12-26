//! Evaluator-side agent (`hx-eval`) library implementation.
//!
//! Manages `$HX_EVAL` layout, verified read-only pinned artifacts, single evaluator lock (`fs2`),
//! D20 job execution (lead-in + palindromic rounds), fault detection (D21 / M0-T02),
//! foreign-process waiting without signalling (M0-T09), and detached/resumable execution (M0-T07).

use crate::common::{
    atomic_write_bytes, atomic_write_json, build_d20_order, build_step_env, compute_artifact_hash,
    copy_dir_readonly, copy_dir_writable, current_program_hash, default_safe_path, hash_bytes,
    is_process_alive, remove_tree_force, set_tree_readonly, terminate_own_process_group,
    validate_d20_arm_name, validate_job_id, ArmRole, ArmSpec, BenchError, ForeignSighting,
    ProtocolClock, ProtocolConfig, Result, ScratchDir, TrialRecord, VoidReason,
};
use chrono::{DateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Status of a job on the evaluator host (01-architecture.md §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalJobStatus {
    Absent,
    Waiting,
    Running,
    Finished,
    Failed,
}

/// Device state reported by `hx-eval device` (01-architecture.md §4.3, 03-pack-interface.md §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    Free,
    Ours,
    Busy,
}

/// Process entry returned by `run --device`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceProcess {
    pub what: String,
    pub ours: bool,
}

/// Raw JSON output from pack's `run --device` (03-pack-interface.md §5.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawDeviceOutput {
    pub v: u32,
    pub state: String,
    #[serde(default)]
    pub temp_c: Option<f64>,
    #[serde(default)]
    pub processes: Vec<DeviceProcess>,
}

/// Device report returned by `hx-eval device`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceReport {
    pub v: u32,
    pub evaluator_id: String,
    pub program_hash: String,
    pub state: DeviceState,
    pub temp_c: Option<f64>,
    pub processes: Vec<DeviceProcess>,
}

/// Abstraction for probing the evaluator device without ever signalling foreign processes.
pub trait DeviceProbe: Send + Sync {
    /// Probe the device state (free vs busy, temperature, foreign processes).
    fn probe(&self) -> Result<RawDeviceOutput>;
}

/// Device probe that invokes the pack's `run --device` executable with allow-listed env.
#[derive(Debug, Clone)]
pub struct PackDeviceProbe {
    pub pack_dir: PathBuf,
    pub run_cmd: String,
    pub path_var: String,
}

impl DeviceProbe for PackDeviceProbe {
    fn probe(&self) -> Result<RawDeviceOutput> {
        let scratch = ScratchDir::new("device")?;
        let env = build_step_env(&self.path_var, scratch.path(), &self.pack_dir, None)?;
        let exe = self.pack_dir.join(&self.run_cmd);
        let output = Command::new(&exe)
            .arg("--device")
            .current_dir(scratch.path())
            .env_clear()
            .envs(&env)
            .stdin(Stdio::null())
            .output()?;
        if !output.status.success() {
            return Err(BenchError::PackContract(format!(
                "run --device failed with status {:?}: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        let parsed: RawDeviceOutput = serde_json::from_slice(&output.stdout).map_err(|e| {
            BenchError::PackContract(format!(
                "invalid JSON from run --device: {e}; stdout={}",
                String::from_utf8_lossy(&output.stdout)
            ))
        })?;
        if parsed.v != 1 {
            return Err(BenchError::PackContract(format!(
                "unsupported version {} from run --device",
                parsed.v
            )));
        }
        Ok(parsed)
    }
}

/// Device probe backed by a JSON file (matches toy pack `device_file` in packs/toy/README.md §5.4).
/// Also supports an optional mock foreign PID file: if the PID inside exists, device is `busy`
/// without EVER signalling that PID.
#[derive(Debug, Clone)]
pub struct FileDeviceProbe {
    pub device_file: PathBuf,
    pub foreign_pid_file: Option<PathBuf>,
}

impl DeviceProbe for FileDeviceProbe {
    fn probe(&self) -> Result<RawDeviceOutput> {
        if let Some(ref pid_file) = self.foreign_pid_file {
            if pid_file.exists() {
                if let Ok(text) = fs::read_to_string(pid_file) {
                    if let Ok(pid) = text.trim().parse::<u32>() {
                        if is_process_alive(pid) {
                            return Ok(RawDeviceOutput {
                                v: 1,
                                state: "busy".to_string(),
                                temp_c: Some(45.0),
                                processes: vec![DeviceProcess {
                                    what: "unknown process".to_string(),
                                    ours: false,
                                }],
                            });
                        }
                    }
                }
            }
        }

        if !self.device_file.exists() {
            return Ok(RawDeviceOutput {
                v: 1,
                state: "free".to_string(),
                temp_c: Some(40.0),
                processes: Vec::new(),
            });
        }
        let content = fs::read_to_string(&self.device_file)?;
        let parsed: RawDeviceOutput = serde_json::from_str(&content)?;
        Ok(parsed)
    }
}

/// Payload for `hx-eval put <artifact-hash>` when streaming files over stdin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalPutPayload {
    pub files: Vec<EvalPutFile>,
}

/// Single file entry inside `EvalPutPayload`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalPutFile {
    pub path: String,
    pub executable: bool,
    pub content_hex: String,
}

/// Response from `hx-eval put`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalPutResponse {
    pub v: u32,
    pub ok: bool,
    pub evaluator_id: String,
    pub program_hash: String,
    pub artifact_hash: String,
    pub status: String,
}

/// Job specification written to `jobs/<job-id>/job.json` and passed to `hx-eval start <job-id>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalJobSpec {
    pub v: u32,
    pub job_id: String,
    pub evaluator_id: String,
    pub pack_dir: PathBuf,
    pub run_cmd: String,
    pub protocol: ProtocolConfig,
    pub arms: Vec<ArmSpec>,
    /// Execution order of arm names (index 0..lead_in are lead-in trials).
    pub run_order: Vec<String>,
    /// Optional counter name for `trace` jobs (`run --counters <name>`).
    #[serde(default)]
    pub trace_counter: Option<String>,
    /// Optional per-trial timeout in seconds.
    #[serde(default)]
    pub run_timeout_s: Option<u64>,
    /// Optional device probe file override (for synthetic/mock tests).
    #[serde(default)]
    pub device_file: Option<PathBuf>,
    /// Optional foreign PID file (for M0-T09 testing without signalling foreign process).
    #[serde(default)]
    pub foreign_pid_file: Option<PathBuf>,
    /// Poll interval in milliseconds while waiting on device or temperature gate.
    #[serde(default = "default_poll_interval_ms")]
    pub poll_interval_ms: u64,
}

fn default_poll_interval_ms() -> u64 {
    50
}

impl EvalJobSpec {
    /// Validate D20 job structure and arm references.
    pub fn validate(&self) -> Result<()> {
        if self.v != 1 {
            return Err(BenchError::InvalidJob(format!(
                "unsupported job spec version {}",
                self.v
            )));
        }
        validate_job_id(&self.job_id)?;

        let is_trace = self.arms.len() == 1 && self.arms[0].role == ArmRole::Trace;
        if is_trace {
            validate_d20_arm_name(&self.arms[0].name)?;
            if self.run_order.is_empty() {
                return Err(BenchError::InvalidJob(
                    "trace job must have at least one run".to_string(),
                ));
            }
            for arm_name in &self.run_order {
                if arm_name != &self.arms[0].name {
                    return Err(BenchError::InvalidJob(format!(
                        "trace job references unknown arm '{arm_name}'"
                    )));
                }
            }
            return Ok(());
        }

        // Standard D20 job: exactly 3 arms (base, copy, third arm) with names strictly in {"a","b","c"}.
        if self.arms.len() != 3 {
            return Err(BenchError::InvalidJob(format!(
                "D20 job requires exactly 3 arms (base, copy, third), got {}",
                self.arms.len()
            )));
        }
        let mut seen_names = std::collections::BTreeSet::new();
        for arm in &self.arms {
            validate_d20_arm_name(&arm.name)?;
            if !seen_names.insert(arm.name.as_str()) {
                return Err(BenchError::InvalidJob(format!(
                    "duplicate D20 arm name '{}'",
                    arm.name
                )));
            }
        }
        let has_base = self.arms.iter().any(|a| a.role == ArmRole::Base);
        let has_copy = self.arms.iter().any(|a| a.role == ArmRole::Copy);
        if !has_base || !has_copy {
            return Err(BenchError::InvalidJob(
                "D20 job must include both base and copy arms".to_string(),
            ));
        }

        // Verify base and copy are byte-identical (same artifact hash).
        let base_arm = self.arms.iter().find(|a| a.role == ArmRole::Base).unwrap();
        let copy_arm = self.arms.iter().find(|a| a.role == ArmRole::Copy).unwrap();
        if base_arm.artifact != copy_arm.artifact {
            return Err(BenchError::InvalidJob(
                "copy arm must be byte-identical to base arm".to_string(),
            ));
        }

        let expected_order = build_d20_order(self.protocol.rounds, self.protocol.lead_in)?;
        if self.run_order != expected_order {
            return Err(BenchError::InvalidJob(format!(
                "run_order does not match D20 palindromic order: expected {:?}, got {:?}",
                expected_order, self.run_order
            )));
        }
        Ok(())
    }

    fn arm_by_name(&self, name: &str) -> Option<&ArmSpec> {
        self.arms.iter().find(|a| a.name == name)
    }
}

/// Persisted atomic state file (`jobs/<job-id>/state.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalJobStateFile {
    pub v: u32,
    pub job_id: String,
    pub evaluator_id: String,
    pub program_hash: String,
    pub status: EvalJobStatus,
    pub fault: Option<VoidReason>,
    pub detail: Option<String>,
    pub cancelled: bool,
    pub timed_output_wrong: bool,
    pub wait_s: f64,
    pub held_s: f64,
    pub foreign_seen: Vec<ForeignSighting>,
    pub trials_completed: u32,
    pub trials_planned: u32,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
}

/// Response from `hx-eval status <job-id>` (and `start`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalStatusResponse {
    pub v: u32,
    pub job_id: String,
    pub evaluator_id: String,
    pub program_hash: String,
    pub status: EvalJobStatus,
    pub fault: Option<VoidReason>,
    pub detail: Option<String>,
    pub cancelled: bool,
    pub wait_s: f64,
    pub held_s: f64,
    pub foreign_seen: Vec<ForeignSighting>,
    pub trials: Vec<TrialRecord>,
}

/// Complete result returned by `hx-eval collect <job-id>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalCollectResult {
    pub v: u32,
    pub job_id: String,
    pub evaluator_id: String,
    pub program_hash: String,
    pub status: EvalJobStatus,
    pub fault: Option<VoidReason>,
    pub detail: Option<String>,
    pub cancelled: bool,
    pub timed_output_wrong: bool,
    pub wait_s: f64,
    pub held_s: f64,
    pub foreign_seen: Vec<ForeignSighting>,
    pub trials: Vec<TrialRecord>,
    pub result_hash: String,
}

/// Raw JSON output of one trial from pack's `run` (03-pack-interface.md §5.3).
#[derive(Debug, Clone, Deserialize)]
struct RawTrialOutput {
    v: u32,
    ok: bool,
    score: f64,
    process_age_s: f64,
    setup_s: f64,
    path: String,
    #[serde(default)]
    start_temp_c: Option<f64>,
    #[serde(default)]
    counters: Option<serde_json::Value>,
    #[serde(default)]
    telemetry: Option<serde_json::Value>,
}

/// Evaluator-side agent managing `$HX_EVAL`.
#[derive(Clone)]
pub struct EvalAgent {
    root: PathBuf,
    evaluator_id: String,
    program_hash: String,
    path_var: String,
    hx_eval_bin: Option<PathBuf>,
    custom_probe: Option<Arc<dyn DeviceProbe>>,
}

impl EvalAgent {
    /// Create or open an `EvalAgent` rooted at `$HX_EVAL`.
    pub fn new(root: impl Into<PathBuf>, evaluator_id: impl Into<String>) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(root.join("artifacts"))?;
        fs::create_dir_all(root.join("jobs"))?;
        Ok(Self {
            root,
            evaluator_id: evaluator_id.into(),
            program_hash: current_program_hash(),
            path_var: default_safe_path(),
            hx_eval_bin: None,
            custom_probe: None,
        })
    }

    /// Configure the path to the `hx-eval` binary used for detached job spawning.
    pub fn with_eval_binary(mut self, bin: impl Into<PathBuf>) -> Self {
        self.hx_eval_bin = Some(bin.into());
        self
    }

    /// Configure a custom device probe (used for deterministic tests).
    pub fn with_device_probe(mut self, probe: Arc<dyn DeviceProbe>) -> Self {
        self.custom_probe = Some(probe);
        self
    }

    /// Override `PATH` given to pack steps.
    pub fn with_path_var(mut self, path_var: impl Into<String>) -> Self {
        self.path_var = path_var.into();
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn evaluator_id(&self) -> &str {
        &self.evaluator_id
    }

    pub fn program_hash(&self) -> &str {
        &self.program_hash
    }

    pub fn artifact_dir(&self, hash: &str) -> PathBuf {
        self.root.join("artifacts").join(hash)
    }

    pub fn job_dir(&self, job_id: &str) -> Result<PathBuf> {
        validate_job_id(job_id)?;
        Ok(self.root.join("jobs").join(job_id))
    }

    pub fn lock_path(&self) -> PathBuf {
        self.root.join("lock")
    }

    /// Check if our own evaluator lock is currently held (non-blocking probe).
    pub fn is_lock_held(&self) -> bool {
        let lock_path = self.lock_path();
        let Ok(file) = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
        else {
            return false;
        };
        match file.try_lock_exclusive() {
            Ok(()) => {
                let _ = file.unlock();
                false
            }
            Err(_) => true,
        }
    }

    /// Acquire the single evaluator lock (`$HX_EVAL/lock`). Held ONLY during timed runs.
    pub fn acquire_lock(&self) -> Result<EvalLockGuard> {
        let file = self.open_lock_file()?;
        file.lock_exclusive()?;
        Ok(EvalLockGuard { file })
    }

    /// The same lock, or `None` when it is held.
    pub fn try_acquire_lock(&self) -> Result<Option<EvalLockGuard>> {
        let file = self.open_lock_file()?;
        match file.try_lock_exclusive() {
            Ok(()) => Ok(Some(EvalLockGuard { file })),
            Err(e) if e.kind() == fs2::lock_contended_error().kind() => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn open_lock_file(&self) -> Result<File> {
        let lock_path = self.lock_path();
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?)
    }

    /// `hx-eval put <artifact-hash>` from a local source directory.
    ///
    /// Verifies the manifest SHA-256 before storing read-only at `artifacts/<hash>/`.
    /// Safe to repeat (idempotent).
    pub fn put_from_dir(&self, expected_hash: &str, src_dir: &Path) -> Result<EvalPutResponse> {
        validate_hash_string(expected_hash)?;
        let target = self.artifact_dir(expected_hash);
        if target.exists() {
            let actual = compute_artifact_hash(&target)?;
            if actual != expected_hash {
                return Err(BenchError::ArtifactHashMismatch {
                    expected: expected_hash.to_string(),
                    actual,
                });
            }
            return Ok(EvalPutResponse {
                v: 1,
                ok: true,
                evaluator_id: self.evaluator_id.clone(),
                program_hash: self.program_hash.clone(),
                artifact_hash: expected_hash.to_string(),
                status: "present".to_string(),
            });
        }

        let staging = self.root.join("artifacts").join(format!(
            ".staging-{expected_hash}-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        if let Err(err) = copy_dir_writable(src_dir, &staging) {
            let _ = remove_tree_force(&staging);
            return Err(err);
        }
        let actual = match compute_artifact_hash(&staging) {
            Ok(h) => h,
            Err(err) => {
                let _ = remove_tree_force(&staging);
                return Err(err);
            }
        };
        if actual != expected_hash {
            let _ = remove_tree_force(&staging);
            return Err(BenchError::ArtifactHashMismatch {
                expected: expected_hash.to_string(),
                actual,
            });
        }

        if let Err(err) = fs::rename(&staging, &target) {
            let _ = remove_tree_force(&staging);
            // Handle concurrent idempotent put race cleanly.
            if target.exists() && compute_artifact_hash(&target)? == expected_hash {
                return Ok(EvalPutResponse {
                    v: 1,
                    ok: true,
                    evaluator_id: self.evaluator_id.clone(),
                    program_hash: self.program_hash.clone(),
                    artifact_hash: expected_hash.to_string(),
                    status: "present".to_string(),
                });
            }
            return Err(BenchError::Io(err));
        }
        set_tree_readonly(&target)?;

        Ok(EvalPutResponse {
            v: 1,
            ok: true,
            evaluator_id: self.evaluator_id.clone(),
            program_hash: self.program_hash.clone(),
            artifact_hash: expected_hash.to_string(),
            status: "stored".to_string(),
        })
    }

    /// `hx-eval put <artifact-hash>` from a JSON file bundle (for stdin / SSH transport).
    pub fn put_from_payload(
        &self,
        expected_hash: &str,
        payload: &EvalPutPayload,
    ) -> Result<EvalPutResponse> {
        validate_hash_string(expected_hash)?;
        let tmp = ScratchDir::new("put")?;
        for file in &payload.files {
            if file.path.is_empty()
                || file.path.starts_with('/')
                || file.path.split('/').any(|s| s == "..")
            {
                return Err(BenchError::InvalidJob(format!(
                    "invalid artifact relative path '{}'",
                    file.path
                )));
            }
            let bytes = hex::decode(&file.content_hex).map_err(|e| {
                BenchError::InvalidJob(format!("invalid hex content for '{}': {e}", file.path))
            })?;
            let dst = tmp.path().join(&file.path);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&dst, &bytes)?;
            #[cfg(unix)]
            {
                let mode = if file.executable { 0o755 } else { 0o644 };
                fs::set_permissions(&dst, fs::Permissions::from_mode(mode))?;
            }
        }
        self.put_from_dir(expected_hash, tmp.path())
    }

    /// Verify all artifacts referenced by `spec` exist on the evaluator and match their hashes (M0-T06).
    pub fn verify_job_artifacts(&self, spec: &EvalJobSpec) -> Result<()> {
        for arm in &spec.arms {
            validate_hash_string(&arm.artifact)?;
            let dir = self.artifact_dir(&arm.artifact);
            if !dir.exists() {
                return Err(BenchError::ArtifactNotFound(arm.artifact.clone()));
            }
            let actual = compute_artifact_hash(&dir)?;
            if actual != arm.artifact {
                return Err(BenchError::ArtifactHashMismatch {
                    expected: arm.artifact.clone(),
                    actual,
                });
            }
        }
        Ok(())
    }

    /// Register a job on disk without starting it yet (idempotent by `job_id`).
    ///
    /// Returns `(already_existed, current_status)`.
    pub fn register_job(&self, spec: &EvalJobSpec) -> Result<(bool, EvalStatusResponse)> {
        spec.validate()?;
        let job_dir = self.job_dir(&spec.job_id)?;
        let state_path = job_dir.join("state.json");
        if state_path.exists() {
            // Idempotent: known job id returns its present state and starts nothing (M0-T07).
            return Ok((true, self.status(&spec.job_id)?));
        }

        // Refuse to start if any artifact hash mismatches or is missing (M0-T06).
        self.verify_job_artifacts(spec)?;

        fs::create_dir_all(job_dir.join("log"))?;
        // Materialize separate per-arm directories (a, b, c) so base and copy have distinct paths
        // while keeping identical verified bytes (04-measuring-service.md §2, packs/toy §5.1).
        let arms_root = job_dir.join("arms");
        if arms_root.exists() {
            remove_tree_force(&arms_root)?;
        }
        fs::create_dir_all(&arms_root)?;
        for arm in &spec.arms {
            let src = self.artifact_dir(&arm.artifact);
            let dst = arms_root.join(&arm.name);
            copy_dir_readonly(&src, &dst)?;
            let copied_hash = compute_artifact_hash(&dst)?;
            if copied_hash != arm.artifact {
                return Err(BenchError::ArtifactHashMismatch {
                    expected: arm.artifact.clone(),
                    actual: copied_hash,
                });
            }
        }

        atomic_write_json(&job_dir.join("job.json"), spec)?;
        let initial_state = EvalJobStateFile {
            v: 1,
            job_id: spec.job_id.clone(),
            evaluator_id: self.evaluator_id.clone(),
            program_hash: self.program_hash.clone(),
            status: EvalJobStatus::Waiting,
            fault: None,
            detail: None,
            cancelled: false,
            timed_output_wrong: false,
            wait_s: 0.0,
            held_s: 0.0,
            foreign_seen: Vec::new(),
            trials_completed: 0,
            trials_planned: spec.run_order.len() as u32,
            created_at: Utc::now(),
            started_at: None,
            ended_at: None,
        };
        atomic_write_json(&state_path, &initial_state)?;
        Ok((false, self.status(&spec.job_id)?))
    }

    /// `hx-eval start <job-id>`: register and launch detached execution in its own process group.
    ///
    /// Safe to repeat: if `job_id` is already known, returns its present state and starts nothing.
    pub fn start_detached(&self, spec: &EvalJobSpec) -> Result<EvalStatusResponse> {
        let (existed, status) = self.register_job(spec)?;
        if existed {
            return Ok(status);
        }

        let bin = match &self.hx_eval_bin {
            Some(p) => p.clone(),
            None => std::env::current_exe()?,
        };
        let job_dir = self.job_dir(&spec.job_id)?;
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(job_dir.join("log").join("worker.log"))?;
        let log_err = log_file.try_clone()?;

        let mut cmd = Command::new(&bin);
        cmd.arg("--root")
            .arg(&self.root)
            .arg("--evaluator-id")
            .arg(&self.evaluator_id)
            .arg("_run-job")
            .arg(&spec.job_id)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err));

        #[cfg(unix)]
        {
            // Detached process group so killing the caller/supervisor leaves the job running (M0-T07).
            cmd.process_group(0);
        }

        let child = cmd.spawn()?;
        let pid = child.id();
        atomic_write_bytes(&job_dir.join("worker.pid"), pid.to_string().as_bytes())?;
        // Deliberately do not wait on `child`: it runs detached.
        drop(child);

        self.status(&spec.job_id)
    }

    /// Execute a registered job synchronously (invoked by detached `_run-job` or directly in tests).
    pub fn execute_job_sync(&self, job_id: &str) -> Result<EvalCollectResult> {
        let job_dir = self.job_dir(job_id)?;
        // Hold a per-job exclusive worker lock while executing so `cancel()` and `status()` can
        // verify process identity and never signal a recycled PID.
        let _worker_lock = acquire_file_lock(&job_dir.join("worker.lock"))?;
        let _ = atomic_write_bytes(
            &job_dir.join("worker.pid"),
            std::process::id().to_string().as_bytes(),
        );
        let spec: EvalJobSpec =
            serde_json::from_str(&fs::read_to_string(job_dir.join("job.json"))?)?;
        let state_path = job_dir.join("state.json");
        let mut state: EvalJobStateFile = serde_json::from_str(&fs::read_to_string(&state_path)?)?;

        if matches!(
            state.status,
            EvalJobStatus::Finished | EvalJobStatus::Failed
        ) {
            return self.collect(job_id);
        }

        // Re-verify artifact hashes right before execution (M0-T06).
        self.verify_job_artifacts(&spec)?;

        let probe = self.probe_for_job(&spec);
        let poll_interval = Duration::from_millis(spec.poll_interval_ms.max(5));
        let wait_start = Instant::now();

        // Step 1: Wait until the device is free of foreign processes, WITHOUT taking the lock
        // and WITHOUT ever signalling any foreign process (04-measuring-service.md §5, M0-T09).
        let lock_guard = loop {
            if self.is_cancelled(job_id) {
                return self.finalize_cancelled(job_id, &mut state);
            }

            let dev = probe.probe()?;
            if is_foreign_busy(&dev) {
                let sighting_what = foreign_label(&dev);
                let now_s = wait_start.elapsed().as_secs_f64();
                record_foreign_sighting(&mut state.foreign_seen, &sighting_what, now_s);
                state.wait_s = now_s;
                state.status = EvalJobStatus::Waiting;
                atomic_write_json(&state_path, &state)?;
                std::thread::sleep(poll_interval);
                continue;
            }

            // Acquire lock immediately before starting the timed run.
            let guard = self.acquire_lock()?;

            // Double-check device once lock is held; if foreign process appeared, release lock and wait.
            let dev_after = probe.probe()?;
            if is_foreign_busy(&dev_after) {
                drop(guard);
                let sighting_what = foreign_label(&dev_after);
                let now_s = wait_start.elapsed().as_secs_f64();
                record_foreign_sighting(&mut state.foreign_seen, &sighting_what, now_s);
                state.wait_s = now_s;
                state.status = EvalJobStatus::Waiting;
                atomic_write_json(&state_path, &state)?;
                std::thread::sleep(poll_interval);
                continue;
            }

            state.wait_s = wait_start.elapsed().as_secs_f64();
            break guard;
        };

        // Lock is now held. Record start time and mark running.
        let held_start = Instant::now();
        state.status = EvalJobStatus::Running;
        state.started_at = Some(Utc::now());
        atomic_write_json(&state_path, &state)?;

        let trials_path = job_dir.join("trials.jsonl");
        let mut recorded_trials: Vec<TrialRecord> = read_trials_jsonl(&trials_path)?;
        let start_idx = recorded_trials.len() as u32;

        let mut fault: Option<VoidReason> = None;
        let mut detail: Option<String> = None;
        let mut timed_output_wrong = false;

        for (pos, arm_name) in spec.run_order.iter().enumerate() {
            let idx = pos as u32;
            if idx < start_idx {
                continue;
            }
            if self.is_cancelled(job_id) {
                drop(lock_guard);
                state.held_s = held_start.elapsed().as_secs_f64();
                return self.finalize_cancelled(job_id, &mut state);
            }

            // Before each trial, check device for foreign process and temperature gate.
            let dev = probe.probe()?;
            if is_foreign_busy(&dev) {
                let now_s = wait_start.elapsed().as_secs_f64();
                record_foreign_sighting(&mut state.foreign_seen, &foreign_label(&dev), now_s);
                fault = Some(VoidReason::ForeignProcess);
                detail = Some(format!(
                    "foreign process appeared during timed run before trial {idx}: {}",
                    foreign_label(&dev)
                ));
                break;
            }

            if let Some(max_temp) = spec.protocol.start_temp_max_c {
                let timeout_s = spec.protocol.gate_timeout_s.unwrap_or(300.0);
                let gate_start = Instant::now();
                let mut gate_ok = false;
                loop {
                    if self.is_cancelled(job_id) {
                        drop(lock_guard);
                        state.held_s = held_start.elapsed().as_secs_f64();
                        return self.finalize_cancelled(job_id, &mut state);
                    }
                    let d = probe.probe()?;
                    if is_foreign_busy(&d) {
                        let now_s = wait_start.elapsed().as_secs_f64();
                        record_foreign_sighting(&mut state.foreign_seen, &foreign_label(&d), now_s);
                        fault = Some(VoidReason::ForeignProcess);
                        detail = Some(format!(
                            "foreign process appeared during temperature gate before trial {idx}"
                        ));
                        break;
                    }
                    match d.temp_c {
                        Some(t) if t.is_finite() && t <= max_temp => {
                            gate_ok = true;
                            break;
                        }
                        None => {
                            // Fail closed: unavailable temperature must wait until a valid reading
                            // arrives or gate_timeout_s expires.
                        }
                        Some(_) => {}
                    }
                    if gate_start.elapsed().as_secs_f64() >= timeout_s {
                        fault = Some(VoidReason::TemperatureGate);
                        detail = Some(match d.temp_c {
                            None => format!(
                                "temperature reading unavailable (temp_c=None) within {timeout_s}s before trial {idx}"
                            ),
                            Some(t) => format!(
                                "temperature {t}C did not reach <= {max_temp}C within {timeout_s}s before trial {idx}"
                            ),
                        });
                        break;
                    }
                    std::thread::sleep(poll_interval);
                }
                if !gate_ok {
                    break;
                }
            }

            let arm = spec
                .arm_by_name(arm_name)
                .ok_or_else(|| BenchError::InvalidJob(format!("unknown arm '{arm_name}'")))?;
            let arm_dir = job_dir.join("arms").join(&arm.name);
            let lead_in = idx < spec.protocol.lead_in;

            let trial_outcome =
                self.run_single_trial(&spec, &job_dir, arm, &arm_dir, idx, lead_in)?;

            if matches!(trial_outcome, TrialExecOutcome::Cancelled) {
                drop(lock_guard);
                state.held_s = held_start.elapsed().as_secs_f64();
                return self.finalize_cancelled(job_id, &mut state);
            }

            // Check foreign process immediately after trial too (detect appearance during trial).
            let dev_post = probe.probe()?;
            let foreign_during = if is_foreign_busy(&dev_post) {
                let now_s = wait_start.elapsed().as_secs_f64();
                record_foreign_sighting(&mut state.foreign_seen, &foreign_label(&dev_post), now_s);
                true
            } else {
                false
            };

            match trial_outcome {
                TrialExecOutcome::Recorded {
                    trial,
                    elapsed_s,
                    wrong_timed_output,
                } => {
                    let trial = *trial;
                    append_trial_jsonl(&trials_path, &trial)?;
                    recorded_trials.push(trial.clone());
                    state.trials_completed = recorded_trials.len() as u32;
                    atomic_write_json(&state_path, &state)?;

                    if foreign_during && fault.is_none() {
                        fault = Some(VoidReason::ForeignProcess);
                        detail = Some(format!(
                            "foreign process observed during trial {idx}: {}",
                            foreign_label(&dev_post)
                        ));
                        break;
                    }

                    // Check timed output correctness (for non-ceiling arms, ok=false is missing_trial).
                    if wrong_timed_output && fault.is_none() {
                        timed_output_wrong = true;
                        fault = Some(VoidReason::MissingTrial);
                        detail = Some(format!(
                            "trial {idx} ({}) reported ok=false during timed run",
                            arm.name
                        ));
                        break;
                    }

                    // Check expected_path (silent fallback voids job).
                    if let (Some(ref expected), Some(ref actual_path)) =
                        (&arm.expected_path, &trial.path)
                    {
                        if actual_path != expected && fault.is_none() {
                            fault = Some(VoidReason::FallbackPath);
                            detail = Some(format!(
                                "trial {idx} arm '{}' took path '{actual_path}', expected '{expected}'",
                                arm.name
                            ));
                            break;
                        }
                    }

                    // Real-clock sanity check on reported process_age_s (M0-T02, 03-pack-interface.md §5.3).
                    if spec.protocol.clock == ProtocolClock::Real {
                        if let Some(age) = trial.process_age_s {
                            if age < 0.0 || age > elapsed_s + spec.protocol.age_tolerance_s + 0.05 {
                                fault = Some(VoidReason::UnequalProcessAge);
                                detail = Some(format!(
                                    "trial {idx} reported impossible process_age_s={age:.4}s vs wall clock {elapsed_s:.4}s"
                                ));
                                break;
                            }
                        }
                    }
                }
                TrialExecOutcome::Failed { reason } => {
                    fault = Some(VoidReason::MissingTrial);
                    detail = Some(format!("trial {idx} failed: {reason}"));
                    break;
                }
                TrialExecOutcome::Cancelled => {
                    drop(lock_guard);
                    state.held_s = held_start.elapsed().as_secs_f64();
                    return self.finalize_cancelled(job_id, &mut state);
                }
            }
        }

        // Release evaluator lock immediately after last trial (04-measuring-service.md §5).
        drop(lock_guard);
        state.held_s = held_start.elapsed().as_secs_f64();

        // Check equal process_age_s across all counted trials (M0-T02, D21).
        if fault.is_none() {
            let counted_ages: Vec<f64> = recorded_trials
                .iter()
                .filter(|t| !t.lead_in)
                .filter_map(|t| t.process_age_s)
                .collect();
            if counted_ages.len() >= 2 {
                let min_age = counted_ages.iter().copied().fold(f64::INFINITY, f64::min);
                let max_age = counted_ages
                    .iter()
                    .copied()
                    .fold(f64::NEG_INFINITY, f64::max);
                if (max_age - min_age) > spec.protocol.age_tolerance_s {
                    fault = Some(VoidReason::UnequalProcessAge);
                    detail = Some(format!(
                        "process_age_s spread {diff:.4}s exceeds tolerance {tol:.4}s (min={min_age:.4}, max={max_age:.4})",
                        diff = max_age - min_age,
                        tol = spec.protocol.age_tolerance_s
                    ));
                }
            }
        }

        // Verify all planned trials exist if no earlier fault was recorded.
        if fault.is_none() && recorded_trials.len() != spec.run_order.len() {
            fault = Some(VoidReason::MissingTrial);
            detail = Some(format!(
                "expected {} trials, recorded {}",
                spec.run_order.len(),
                recorded_trials.len()
            ));
        }

        state.status = EvalJobStatus::Finished;
        state.fault = fault;
        state.detail = detail;
        state.timed_output_wrong = timed_output_wrong;
        state.trials_completed = recorded_trials.len() as u32;
        state.ended_at = Some(Utc::now());
        atomic_write_json(&state_path, &state)?;

        self.collect(job_id)
    }

    fn run_single_trial(
        &self,
        spec: &EvalJobSpec,
        job_dir: &Path,
        arm: &ArmSpec,
        arm_dir: &Path,
        idx: u32,
        lead_in: bool,
    ) -> Result<TrialExecOutcome> {
        let scratch = ScratchDir::new("device")?;
        // Capture stdout/stderr in a separate harness-owned directory outside the child's
        // cwd/HOME/TMPDIR so code under test cannot overwrite `.hx_stdout.json` to forge scores.
        let capture_dir = ScratchDir::new("trial-io")?;
        let env = build_step_env(
            &self.path_var,
            scratch.path(),
            &spec.pack_dir,
            Some((&spec.job_id, idx, spec.protocol.start_age_s)),
        )?;

        let stdout_path = capture_dir.path().join(".hx_stdout.json");
        let stderr_path = capture_dir.path().join(".hx_stderr.log");
        let stdout_file = File::create(&stdout_path)?;
        let stderr_file = File::create(&stderr_path)?;

        let exe = spec.pack_dir.join(&spec.run_cmd);
        let mut cmd = Command::new(&exe);
        cmd.arg(arm_dir);
        if arm.role == ArmRole::Trace {
            if let Some(ref counter) = spec.trace_counter {
                cmd.arg("--counters").arg(counter);
            }
        }
        cmd.current_dir(scratch.path())
            .env_clear()
            .envs(&env)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file));

        #[cfg(unix)]
        {
            cmd.process_group(0);
        }

        let started_at = Utc::now();
        let wall_start = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                return Ok(TrialExecOutcome::Failed {
                    reason: format!("failed to spawn run executable: {e}"),
                });
            }
        };

        let child_pid = child.id();
        let trial_pid_path = job_dir.join("trial.pid");
        let _ = atomic_write_bytes(&trial_pid_path, child_pid.to_string().as_bytes());
        struct TrialPidCleanup(PathBuf);
        impl Drop for TrialPidCleanup {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let _trial_pid_cleanup = TrialPidCleanup(trial_pid_path);

        let timeout = spec.run_timeout_s.map(Duration::from_secs);
        let mut was_cancelled = false;
        let exit_status = loop {
            match child.try_wait()? {
                Some(status) => break Some(status),
                None => {
                    if self.is_cancelled(&spec.job_id) {
                        was_cancelled = true;
                        terminate_own_process_group(child_pid, 200);
                        let _ = child.wait();
                        break None;
                    }
                    if let Some(limit) = timeout {
                        if wall_start.elapsed() > limit {
                            terminate_own_process_group(child_pid, 200);
                            let _ = child.wait();
                            break None;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        };

        if was_cancelled {
            return Ok(TrialExecOutcome::Cancelled);
        }

        let elapsed_s = wall_start.elapsed().as_secs_f64();
        let Some(status) = exit_status else {
            return Ok(TrialExecOutcome::Failed {
                reason: format!("trial {idx} exceeded timeout"),
            });
        };

        let stdout_bytes = fs::read(&stdout_path).unwrap_or_default();
        let stderr_text = fs::read_to_string(&stderr_path).unwrap_or_default();

        // Exit code 0 or 1 may carry valid JSON (exit 1 with ok:false is expected for ceiling arms).
        let code = status.code();
        if !matches!(code, Some(0) | Some(1)) {
            return Ok(TrialExecOutcome::Failed {
                reason: format!(
                    "trial process exited abnormally (status={status}, stderr={})",
                    stderr_text.trim()
                ),
            });
        }

        let parsed: RawTrialOutput = match serde_json::from_slice(&stdout_bytes) {
            Ok(p) => p,
            Err(e) => {
                return Ok(TrialExecOutcome::Failed {
                    reason: format!(
                        "invalid trial JSON (exit={code:?}): {e}; stdout={}",
                        String::from_utf8_lossy(&stdout_bytes).trim()
                    ),
                });
            }
        };
        if parsed.v != 1 {
            return Ok(TrialExecOutcome::Failed {
                reason: format!("unsupported trial JSON version {}", parsed.v),
            });
        }

        let wrong_timed_output = !parsed.ok && arm.role != ArmRole::Ceiling;

        let trial = TrialRecord {
            job: spec.job_id.clone(),
            index: idx,
            arm: arm.name.clone(),
            role: arm.role,
            artifact: arm.artifact.clone(),
            lead_in,
            interrupted: false,
            ok: parsed.ok,
            score: Some(parsed.score),
            process_age_s: Some(parsed.process_age_s),
            setup_s: Some(parsed.setup_s),
            path: Some(parsed.path),
            start_temp_c: parsed.start_temp_c,
            seconds: Some(elapsed_s),
            counters: parsed.counters,
            telemetry: parsed.telemetry,
            started_at,
        };

        Ok(TrialExecOutcome::Recorded {
            trial: Box::new(trial),
            elapsed_s,
            wrong_timed_output,
        })
    }

    /// `hx-eval status <job-id>`: report current state and trials collected so far.
    pub fn status(&self, job_id: &str) -> Result<EvalStatusResponse> {
        let job_dir = self.job_dir(job_id)?;
        let state_path = job_dir.join("state.json");
        if !state_path.exists() {
            return Ok(EvalStatusResponse {
                v: 1,
                job_id: job_id.to_string(),
                evaluator_id: self.evaluator_id.clone(),
                program_hash: self.program_hash.clone(),
                status: EvalJobStatus::Absent,
                fault: None,
                detail: None,
                cancelled: false,
                wait_s: 0.0,
                held_s: 0.0,
                foreign_seen: Vec::new(),
                trials: Vec::new(),
            });
        }

        let state: EvalJobStateFile = serde_json::from_str(&fs::read_to_string(&state_path)?)?;
        let trials = read_trials_jsonl(&job_dir.join("trials.jsonl"))?;

        // If a detached worker PID/lock was recorded and state is still Waiting/Running, check liveness.
        let mut effective_status = state.status;
        if matches!(
            state.status,
            EvalJobStatus::Waiting | EvalJobStatus::Running
        ) {
            let lock_path = job_dir.join("worker.lock");
            let pid_path = job_dir.join("worker.pid");
            let worker_dead = if lock_path.exists() {
                !is_file_lock_held(&lock_path)
            } else if pid_path.exists() {
                fs::read_to_string(&pid_path)
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .map(|pid| !is_process_alive(pid))
                    .unwrap_or(false)
            } else {
                false
            };
            if worker_dead {
                // Re-read state.json once in case the worker finished right as it exited.
                let refreshed: EvalJobStateFile =
                    serde_json::from_str(&fs::read_to_string(&state_path)?)?;
                if matches!(
                    refreshed.status,
                    EvalJobStatus::Waiting | EvalJobStatus::Running
                ) {
                    effective_status = EvalJobStatus::Failed;
                } else {
                    effective_status = refreshed.status;
                }
            }
        }

        Ok(EvalStatusResponse {
            v: 1,
            job_id: state.job_id,
            evaluator_id: self.evaluator_id.clone(),
            program_hash: self.program_hash.clone(),
            status: effective_status,
            fault: state.fault,
            detail: state.detail,
            cancelled: state.cancelled,
            wait_s: state.wait_s,
            held_s: state.held_s,
            foreign_seen: state.foreign_seen,
            trials,
        })
    }

    /// `hx-eval collect <job-id>`: return complete raw result and its SHA-256 hash.
    pub fn collect(&self, job_id: &str) -> Result<EvalCollectResult> {
        let job_dir = self.job_dir(job_id)?;
        let state_path = job_dir.join("state.json");
        if !state_path.exists() {
            return Err(BenchError::JobNotFound(job_id.to_string()));
        }

        let status_view = self.status(job_id)?;
        let state: EvalJobStateFile = serde_json::from_str(&fs::read_to_string(&state_path)?)?;
        let mut trials = status_view.trials;

        // Trials of a failed or cancelled job are marked interrupted so they never enter verdicts.
        if status_view.status == EvalJobStatus::Failed || state.cancelled {
            for t in &mut trials {
                t.interrupted = true;
            }
        }

        let hash_input = serde_json::to_vec(&serde_json::json!({
            "job_id": &state.job_id,
            "evaluator_id": &self.evaluator_id,
            "program_hash": &self.program_hash,
            "status": status_view.status,
            "fault": state.fault,
            "cancelled": state.cancelled,
            "wait_s": state.wait_s,
            "held_s": state.held_s,
            "foreign_seen": &state.foreign_seen,
            "trials": &trials,
        }))?;
        let result_hash = hash_bytes(&hash_input);

        Ok(EvalCollectResult {
            v: 1,
            job_id: state.job_id,
            evaluator_id: self.evaluator_id.clone(),
            program_hash: self.program_hash.clone(),
            status: status_view.status,
            fault: state.fault,
            detail: state.detail,
            cancelled: state.cancelled,
            timed_output_wrong: state.timed_output_wrong,
            wait_s: state.wait_s,
            held_s: state.held_s,
            foreign_seen: state.foreign_seen,
            trials,
            result_hash,
        })
    }

    /// `hx-eval forget <job-id>`: delete a job's files once collected by the harness (idempotent).
    pub fn forget(&self, job_id: &str) -> Result<serde_json::Value> {
        let job_dir = self.job_dir(job_id)?;
        if job_dir.exists() {
            remove_tree_force(&job_dir)?;
        }
        Ok(serde_json::json!({
            "v": 1,
            "ok": true,
            "job_id": job_id,
            "evaluator_id": self.evaluator_id,
            "program_hash": self.program_hash,
            "status": "forgotten",
        }))
    }

    /// `hx-eval cancel <job-id>`: end ONLY our own job and release the lock (idempotent).
    ///
    /// Never signals or kills any foreign process.
    pub fn cancel(&self, job_id: &str) -> Result<EvalStatusResponse> {
        let job_dir = self.job_dir(job_id)?;
        let state_path = job_dir.join("state.json");
        if !state_path.exists() {
            return self.status(job_id);
        }

        let mut state: EvalJobStateFile = serde_json::from_str(&fs::read_to_string(&state_path)?)?;
        if matches!(
            state.status,
            EvalJobStatus::Finished | EvalJobStatus::Failed
        ) {
            return self.status(job_id);
        }

        atomic_write_bytes(&job_dir.join("cancel.flag"), b"cancelled\n")?;

        // Give the running worker a brief cooperative window to notice `cancel.flag`, cleanly
        // terminate its child trial process group, release `$HX_EVAL/lock`, and update state.json.
        let worker_lock_path = job_dir.join("worker.lock");
        let coop_deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < coop_deadline {
            let refreshed: EvalJobStateFile =
                serde_json::from_str(&fs::read_to_string(&state_path)?)?;
            if matches!(
                refreshed.status,
                EvalJobStatus::Finished | EvalJobStatus::Failed
            ) {
                break;
            }
            if worker_lock_path.exists() && !is_file_lock_held(&worker_lock_path) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        // Only signal recorded PIDs when `worker.lock` is STILL exclusively held by our worker,
        // preventing PID-reuse signalling against unrelated processes.
        if worker_lock_path.exists() && is_file_lock_held(&worker_lock_path) {
            let trial_pid_path = job_dir.join("trial.pid");
            if let Ok(tpid_str) = fs::read_to_string(&trial_pid_path) {
                if let Ok(tpid) = tpid_str.trim().parse::<u32>() {
                    if tpid != std::process::id() {
                        terminate_own_process_group(tpid, 300);
                    }
                }
            }
            let pid_path = job_dir.join("worker.pid");
            if let Ok(pid_str) = fs::read_to_string(&pid_path) {
                if let Ok(pid) = pid_str.trim().parse::<u32>() {
                    if pid != std::process::id() {
                        terminate_own_process_group(pid, 500);
                    }
                }
            }
        }

        // Re-read state in case worker already updated it on cancel; otherwise mark cancelled now.
        state = serde_json::from_str(&fs::read_to_string(&state_path)?)?;
        if !matches!(
            state.status,
            EvalJobStatus::Finished | EvalJobStatus::Failed
        ) {
            let _ = self.finalize_cancelled(job_id, &mut state)?;
        }

        self.status(job_id)
    }

    /// `hx-eval device`: report whether the evaluator device is free, ours, or held by a foreign process.
    pub fn device(&self, probe: Option<&dyn DeviceProbe>) -> Result<DeviceReport> {
        let raw = if let Some(p) = probe {
            p.probe()?
        } else if let Some(ref p) = self.custom_probe {
            p.probe()?
        } else {
            RawDeviceOutput {
                v: 1,
                state: "free".to_string(),
                temp_c: None,
                processes: Vec::new(),
            }
        };

        let state = if is_foreign_busy(&raw) {
            DeviceState::Busy
        } else if self.is_lock_held() || raw.processes.iter().any(|p| p.ours) {
            DeviceState::Ours
        } else {
            DeviceState::Free
        };

        Ok(DeviceReport {
            v: 1,
            evaluator_id: self.evaluator_id.clone(),
            program_hash: self.program_hash.clone(),
            state,
            temp_c: raw.temp_c,
            processes: raw.processes,
        })
    }

    fn is_cancelled(&self, job_id: &str) -> bool {
        self.job_dir(job_id)
            .map(|d| d.join("cancel.flag").exists())
            .unwrap_or(false)
    }

    fn finalize_cancelled(
        &self,
        job_id: &str,
        state: &mut EvalJobStateFile,
    ) -> Result<EvalCollectResult> {
        let job_dir = self.job_dir(job_id)?;
        let trials_path = job_dir.join("trials.jsonl");
        let mut trials = read_trials_jsonl(&trials_path)?;
        for t in &mut trials {
            t.interrupted = true;
        }
        rewrite_trials_jsonl(&trials_path, &trials)?;

        state.status = EvalJobStatus::Failed;
        state.cancelled = true;
        state.detail = Some("job cancelled".to_string());
        state.ended_at = Some(Utc::now());
        atomic_write_json(&job_dir.join("state.json"), state)?;
        self.collect(job_id)
    }

    fn probe_for_job(&self, spec: &EvalJobSpec) -> Arc<dyn DeviceProbe> {
        if let Some(ref probe) = self.custom_probe {
            return Arc::clone(probe);
        }
        if spec.device_file.is_some() || spec.foreign_pid_file.is_some() {
            return Arc::new(FileDeviceProbe {
                device_file: spec
                    .device_file
                    .clone()
                    .unwrap_or_else(|| self.root.join("nonexistent-device.json")),
                foreign_pid_file: spec.foreign_pid_file.clone(),
            });
        }
        Arc::new(PackDeviceProbe {
            pack_dir: spec.pack_dir.clone(),
            run_cmd: spec.run_cmd.clone(),
            path_var: self.path_var.clone(),
        })
    }

    /// Ensure an artifact directory on disk is strictly read-only (useful for verification tests).
    pub fn ensure_artifact_readonly(&self, hash: &str) -> Result<()> {
        set_tree_readonly(&self.artifact_dir(hash))
    }
}

/// RAII guard for the single evaluator lock (`$HX_EVAL/lock`).
pub struct EvalLockGuard {
    file: File,
}

impl Drop for EvalLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

enum TrialExecOutcome {
    Recorded {
        trial: Box<TrialRecord>,
        elapsed_s: f64,
        wrong_timed_output: bool,
    },
    Failed {
        reason: String,
    },
    Cancelled,
}

struct FileLockGuard {
    file: File,
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn acquire_file_lock(path: &Path) -> Result<FileLockGuard> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    file.lock_exclusive()?;
    Ok(FileLockGuard { file })
}

fn is_file_lock_held(path: &Path) -> bool {
    let Ok(file) = OpenOptions::new().read(true).write(true).open(path) else {
        return false;
    };
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(_) => true,
    }
}

fn validate_hash_string(hash: &str) -> Result<()> {
    if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(BenchError::InvalidJob(format!(
            "invalid SHA-256 hash '{hash}': expected 64 lowercase hex characters"
        )));
    }
    Ok(())
}

fn is_foreign_busy(raw: &RawDeviceOutput) -> bool {
    let has_foreign_proc = raw.processes.iter().any(|p| !p.ours);
    let busy_without_ours = raw.state == "busy" && !raw.processes.iter().any(|p| p.ours);
    has_foreign_proc || busy_without_ours
}

fn foreign_label(raw: &RawDeviceOutput) -> String {
    raw.processes
        .iter()
        .find(|p| !p.ours)
        .map(|p| p.what.clone())
        .unwrap_or_else(|| "unknown process".to_string())
}

fn record_foreign_sighting(sightings: &mut Vec<ForeignSighting>, what: &str, now_s: f64) {
    if let Some(last) = sightings.last_mut() {
        if last.what == what {
            last.to_s = now_s;
            return;
        }
    }
    sightings.push(ForeignSighting {
        what: what.to_string(),
        from_s: now_s,
        to_s: now_s,
    });
}

fn append_trial_jsonl(path: &Path, trial: &TrialRecord) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let line = serde_json::to_string(trial)?;
    writeln!(file, "{line}")?;
    file.sync_all()?;
    Ok(())
}

fn rewrite_trials_jsonl(path: &Path, trials: &[TrialRecord]) -> Result<()> {
    let mut buf = String::new();
    for t in trials {
        buf.push_str(&serde_json::to_string(t)?);
        buf.push('\n');
    }
    atomic_write_bytes(path, buf.as_bytes())
}

fn read_trials_jsonl(path: &Path) -> Result<Vec<TrialRecord>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut out = Vec::new();
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let trial: TrialRecord = serde_json::from_str(trimmed)?;
        out.push(trial);
    }
    Ok(out)
}
