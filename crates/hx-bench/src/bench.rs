//! Measuring service (`bench`): clean-tree git builds, editable-path enforcement,
//! artifact pinning, correctness gate, permanent `never_exact` ceiling marks,
//! priority queue with ageing, job state machine, and crash reconciliation by job id.

use crate::common::{
    atomic_write_json, build_d20_order, build_step_env, compute_artifact_hash, copy_dir_writable,
    default_safe_path, matches_editable_patterns, remove_tree_force, set_tree_readonly, ArmRole,
    ArmSpec, BenchError, BuildUse, ForeignSighting, JobState, PackConfig, RefusalReason, Result,
    ScratchDir, StepNeeds, TrialRecord, VoidReason,
};
use crate::eval_agent::{EvalAgent, EvalCollectResult, EvalJobSpec, EvalJobStatus};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Request to measure a commit (from owner `hx measure` or a leg's `./ask measure`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeasureRequest {
    pub commit_hash: String,
    pub base_commit: String,
    pub base_artifact: String,
    pub base_expected_path: Option<String>,
    pub use_kind: BuildUse,
    /// Queue priority 1..=6 (1 is highest).
    pub priority: u8,
    pub evaluator_id: String,
    #[serde(default)]
    pub switch: Option<String>,
    #[serde(default)]
    pub force_check: bool,
    #[serde(default)]
    pub removes: Option<String>,
    #[serde(default)]
    pub blind_spot: Option<String>,
    #[serde(default)]
    pub trace_counter: Option<String>,
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub leg: Option<String>,
    /// Optional mock device file / foreign PID file passed through to `hx-eval` for tests.
    #[serde(default)]
    pub device_file: Option<PathBuf>,
    #[serde(default)]
    pub foreign_pid_file: Option<PathBuf>,
    #[serde(default = "default_poll_ms")]
    pub poll_interval_ms: u64,
}

fn default_poll_ms() -> u64 {
    50
}

/// Persisted artifact record (02-data-model.md §7).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRecord {
    pub hash: String,
    pub commit_hash: String,
    pub use_kind: BuildUse,
    pub exact: Option<bool>,
    pub never_exact: bool,
    pub toolchain: String,
    pub flags: String,
    pub expected_path: Option<String>,
    pub checks: Option<serde_json::Value>,
    pub built_at: DateTime<Utc>,
}

/// Persisted series record (02-data-model.md §3.4 & §7).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesRecord {
    pub id: String,
    pub use_kind: BuildUse,
    pub base_commit: String,
    pub base_artifact: String,
    pub base_expected_path: Option<String>,
    pub artifact: Option<String>,
    pub evaluator_id: String,
    pub protocol_version: u32,
    pub switch: Option<String>,
    pub force_check: bool,
    pub removes: Option<String>,
    pub blind_spot: Option<String>,
    pub trace_counter: Option<String>,
    pub consecutive_voids: u32,
    pub opened_at: DateTime<Utc>,
}

/// Persisted job record (02-data-model.md §7 & §10.1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: String,
    pub series: String,
    pub state: JobState,
    pub priority: u8,
    pub commit_hash: String,
    pub base_commit: String,
    pub use_kind: BuildUse,
    pub arms: Option<Vec<ArmSpec>>,
    pub run_order: Option<Vec<String>>,
    pub evaluator_id: String,
    pub protocol_version: u32,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub wait_s: Option<f64>,
    pub held_s: Option<f64>,
    pub foreign_seen: Vec<ForeignSighting>,
    pub refusal: Option<RefusalReason>,
    pub void_reason: Option<VoidReason>,
    pub detail: Option<String>,
    pub raw_hash: Option<String>,
    pub device_file: Option<PathBuf>,
    pub foreign_pid_file: Option<PathBuf>,
    pub poll_interval_ms: u64,
}

/// Action taken for one unfinished job during crash reconciliation (04-measuring-service.md §7, M0-T07).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconcileAction {
    /// Job was in `building` or `checking`; scratch cleaned and returned to `queued`.
    ResetToQueued,
    /// Job is still `waiting` or `running` on evaluator; adopted.
    Adopted,
    /// Job was `finished` on evaluator; collected and marked `done` (or `void` if faulted).
    Collected,
    /// Job was `absent` on evaluator; returned to `ready` for single resubmission from pinned binary.
    Resubmitted,
    /// Job `failed` part-way on evaluator; partial trials marked `interrupted`, job marked `void`, replacement queued.
    FailedPartWay,
    /// Evaluator unreachable; queue held without resubmitting.
    HeldEvaluatorUnreachable,
}

/// Summary of crash reconciliation across all unfinished jobs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub queue_held: bool,
    pub actions: BTreeMap<String, ReconcileAction>,
}

/// Persisted bench state stored atomically in `$HX_HOME/bench_state.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BenchState {
    pub next_series_seq: u64,
    pub next_job_seq: u64,
    pub queue_held: bool,
    pub artifacts: BTreeMap<String, ArtifactRecord>,
    pub series: BTreeMap<String, SeriesRecord>,
    pub jobs: BTreeMap<String, JobRecord>,
    pub trials: Vec<TrialRecord>,
    /// Permanent ceiling marks by commit hash (M0-T05, never cleared).
    pub never_exact_commits: BTreeSet<String>,
    /// Permanent ceiling marks by artifact SHA-256 (M0-T05, never cleared).
    pub never_exact_artifacts: BTreeSet<String>,
    /// Alerts emitted by the bench (e.g. non-reproducible build, consecutive voids, timed_output_wrong).
    pub alerts: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct BuildOutput {
    v: u32,
    ok: bool,
    #[serde(default)]
    toolchain: Option<String>,
    #[serde(default)]
    flags: Option<String>,
    #[serde(default)]
    expected_path: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CheckOutput {
    v: u32,
    exact: bool,
    #[serde(default)]
    checked: Option<u64>,
    #[serde(default)]
    first_difference: Option<u64>,
    #[serde(default)]
    path: Option<String>,
}

/// Measuring service coordinating clean builds, pinning, exactness, queue, and recovery.
pub struct BenchService {
    home_dir: PathBuf,
    pack_dir: PathBuf,
    pack: PackConfig,
    repo_dir: PathBuf,
    path_var: String,
    state: BenchState,
}

impl BenchService {
    /// Open or initialize a `BenchService` at `$HX_HOME`, loading any persisted state.
    pub fn open(
        home_dir: impl Into<PathBuf>,
        pack_dir: impl Into<PathBuf>,
        repo_dir: impl Into<PathBuf>,
    ) -> Result<Self> {
        let home_dir = home_dir.into();
        let pack_dir = pack_dir.into();
        let repo_dir = repo_dir.into();
        let pack = PackConfig::load_from_dir(&pack_dir)?;

        fs::create_dir_all(home_dir.join("artifacts"))?;
        fs::create_dir_all(home_dir.join("build"))?;

        let state_path = home_dir.join("bench_state.json");
        let state = if state_path.exists() {
            serde_json::from_str(&fs::read_to_string(&state_path)?)?
        } else {
            BenchState {
                next_series_seq: 1,
                next_job_seq: 1,
                ..BenchState::default()
            }
        };

        Ok(Self {
            home_dir,
            pack_dir,
            pack,
            repo_dir,
            path_var: default_safe_path(),
            state,
        })
    }

    /// Override `PATH` passed to pack build/check executables.
    pub fn with_path_var(mut self, path_var: impl Into<String>) -> Self {
        self.path_var = path_var.into();
        self
    }

    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    pub fn pack(&self) -> &PackConfig {
        &self.pack
    }

    pub fn state(&self) -> &BenchState {
        &self.state
    }

    pub fn artifact_dir(&self, hash: &str) -> PathBuf {
        self.home_dir.join("artifacts").join(hash)
    }

    fn state_path(&self) -> PathBuf {
        self.home_dir.join("bench_state.json")
    }

    fn persist(&self) -> Result<()> {
        atomic_write_json(&self.state_path(), &self.state)
    }

    /// Enforce permanent `never_exact` ceiling mark for candidate, stack, or release inputs (M0-T05).
    pub fn check_not_marked_ceiling(
        &self,
        commit: Option<&str>,
        artifact: Option<&str>,
    ) -> std::result::Result<(), RefusalReason> {
        if let Some(c) = commit {
            if self.state.never_exact_commits.contains(c) {
                return Err(RefusalReason::MarkedCeiling);
            }
        }
        if let Some(a) = artifact {
            if self.state.never_exact_artifacts.contains(a) {
                return Err(RefusalReason::MarkedCeiling);
            }
        }
        Ok(())
    }

    /// Build, pin, and upload a base commit so series can reference it.
    pub fn prepare_base(
        &mut self,
        commit_hash: &str,
        eval_agent: &EvalAgent,
    ) -> Result<ArtifactRecord> {
        verify_git_commit(&self.repo_dir, commit_hash)?;
        let build_scratch = self.home_dir.join("build").join(format!(
            "base-{}",
            &commit_hash[..commit_hash.len().min(12)]
        ));
        let _ = remove_tree_force(&build_scratch);
        let built = self.run_clean_build(commit_hash, &build_scratch, &[])?;
        let _ = remove_tree_force(&build_scratch);

        if !built.ok {
            return Err(BenchError::PackContract(format!(
                "base build failed: {}",
                built.error.unwrap_or_else(|| "unknown error".to_string())
            )));
        }
        let hash = built.artifact_hash.ok_or_else(|| {
            BenchError::PackContract("base build produced no artifact hash".to_string())
        })?;
        eval_agent.put_from_dir(&hash, &self.artifact_dir(&hash))?;

        let record = ArtifactRecord {
            hash: hash.clone(),
            commit_hash: commit_hash.to_string(),
            use_kind: BuildUse::Base,
            exact: Some(true),
            never_exact: false,
            toolchain: built.toolchain,
            flags: built.flags,
            expected_path: built.expected_path,
            checks: None,
            built_at: Utc::now(),
        };
        self.state.artifacts.insert(hash, record.clone());
        self.persist()?;
        Ok(record)
    }

    /// Submit a measurement request.
    ///
    /// Performs pre-queue checks:
    /// 1. Validates `blind_spot` if named.
    /// 2. Checks changed paths against `pack.editable` BEFORE queueing (refused `path`, M0-T06).
    /// 3. Checks permanent `never_exact` ceiling mark for candidate/stack/release (refused `marked_ceiling`, M0-T05).
    ///
    /// If accepted, creates the series and queues its initial job in state `Queued`.
    pub fn submit_measure(&mut self, req: MeasureRequest) -> Result<JobRecord> {
        if !(1..=6).contains(&req.priority) {
            return Err(BenchError::InvalidJob(format!(
                "priority must be in 1..=6, got {}",
                req.priority
            )));
        }

        let series_id = format!("s{}", self.state.next_series_seq);
        self.state.next_series_seq += 1;
        let job_id = format!("j{}", self.state.next_job_seq);
        self.state.next_job_seq += 1;
        let now = Utc::now();

        let series = SeriesRecord {
            id: series_id.clone(),
            use_kind: req.use_kind,
            base_commit: req.base_commit.clone(),
            base_artifact: req.base_artifact.clone(),
            base_expected_path: req.base_expected_path.clone(),
            artifact: None,
            evaluator_id: req.evaluator_id.clone(),
            protocol_version: self.pack.protocol.version,
            switch: req.switch.clone(),
            force_check: req.force_check,
            removes: req.removes.clone(),
            blind_spot: req.blind_spot.clone(),
            trace_counter: req.trace_counter.clone(),
            consecutive_voids: 0,
            opened_at: now,
        };
        self.state.series.insert(series_id.clone(), series);

        // Helper to record an immediately refused job (never enters `Queued`).
        let make_refused = |reason: RefusalReason, detail: String| JobRecord {
            id: job_id.clone(),
            series: series_id.clone(),
            state: JobState::Refused,
            priority: req.priority,
            commit_hash: req.commit_hash.clone(),
            base_commit: req.base_commit.clone(),
            use_kind: req.use_kind,
            arms: None,
            run_order: None,
            evaluator_id: req.evaluator_id.clone(),
            protocol_version: self.pack.protocol.version,
            created_at: now,
            started_at: None,
            ended_at: Some(now),
            wait_s: None,
            held_s: None,
            foreign_seen: Vec::new(),
            refusal: Some(reason),
            void_reason: None,
            detail: Some(detail),
            raw_hash: None,
            device_file: req.device_file.clone(),
            foreign_pid_file: req.foreign_pid_file.clone(),
            poll_interval_ms: req.poll_interval_ms,
        };

        // 0. Validate blind spot if present.
        if let Some(ref bs) = req.blind_spot {
            if !self.pack.has_blind_spot(bs) {
                let job = make_refused(
                    RefusalReason::BlindSpot,
                    format!("unknown blind_spot '{bs}'"),
                );
                self.state.jobs.insert(job.id.clone(), job.clone());
                self.persist()?;
                return Ok(job);
            }
        }

        // 1. Validate commit exists and every changed path is inside `pack.editable` BEFORE queueing (M0-T06).
        verify_git_commit(&self.repo_dir, &req.commit_hash)?;
        verify_git_commit(&self.repo_dir, &req.base_commit)?;
        let disallowed = check_editable_diff(
            &self.repo_dir,
            &req.base_commit,
            &req.commit_hash,
            &self.pack.editable,
        )?;
        if !disallowed.is_empty() {
            let job = make_refused(
                RefusalReason::Path,
                format!("paths outside editable: {}", disallowed.join(", ")),
            );
            self.state.jobs.insert(job.id.clone(), job.clone());
            self.persist()?;
            return Ok(job);
        }

        // 2. Check permanent `never_exact` ceiling mark for candidate/stack/release (M0-T05).
        if matches!(
            req.use_kind,
            BuildUse::Candidate | BuildUse::Stack | BuildUse::Release
        ) && self
            .check_not_marked_ceiling(Some(&req.commit_hash), None)
            .is_err()
        {
            let job = make_refused(
                RefusalReason::MarkedCeiling,
                format!(
                    "commit '{}' is permanently marked never_exact from a prior ceiling build",
                    req.commit_hash
                ),
            );
            self.state.jobs.insert(job.id.clone(), job.clone());
            self.persist()?;
            return Ok(job);
        }

        let job = JobRecord {
            id: job_id.clone(),
            series: series_id,
            state: JobState::Queued,
            priority: req.priority,
            commit_hash: req.commit_hash,
            base_commit: req.base_commit,
            use_kind: req.use_kind,
            arms: None,
            run_order: None,
            evaluator_id: req.evaluator_id,
            protocol_version: self.pack.protocol.version,
            created_at: now,
            started_at: None,
            ended_at: None,
            wait_s: None,
            held_s: None,
            foreign_seen: Vec::new(),
            refusal: None,
            void_reason: None,
            detail: None,
            raw_hash: None,
            device_file: req.device_file,
            foreign_pid_file: req.foreign_pid_file,
            poll_interval_ms: req.poll_interval_ms,
        };
        self.state.jobs.insert(job.id.clone(), job.clone());
        self.persist()?;
        Ok(job)
    }

    /// Execute the `Queued -> Building -> Checking -> Ready` (or `Refused`) pipeline for a job.
    ///
    /// Runs outside the evaluator lock except when `pack.check.needs == StepNeeds::Evaluator`.
    pub fn build_and_check_job(
        &mut self,
        job_id: &str,
        eval_agent: &EvalAgent,
    ) -> Result<JobRecord> {
        let job = self
            .state
            .jobs
            .get(job_id)
            .cloned()
            .ok_or_else(|| BenchError::JobNotFound(job_id.to_string()))?;
        let series =
            self.state.series.get(&job.series).cloned().ok_or_else(|| {
                BenchError::InvalidJob(format!("missing series '{}'", job.series))
            })?;

        // If series already has a pinned artifact (later job of same series), jump `Queued -> Ready`.
        if let Some(ref pinned_hash) = series.artifact {
            if job.state == JobState::Queued && self.artifact_dir(pinned_hash).exists() {
                let artifact_rec = self.state.artifacts.get(pinned_hash).cloned();
                self.prepare_job_arms_and_ready(
                    job_id,
                    &series,
                    pinned_hash,
                    artifact_rec.and_then(|a| a.expected_path),
                    eval_agent,
                )?;
                return Ok(self.state.jobs[job_id].clone());
            }
        }

        // Transition Queued -> Building.
        self.transition_job(job_id, JobState::Building)?;

        let build_dir = self.home_dir.join("build").join(job_id);
        let _ = remove_tree_force(&build_dir);
        let built = self.run_clean_build(&job.commit_hash, &build_dir, &[])?;
        let _ = remove_tree_force(&build_dir);

        if !built.ok {
            let reason_msg = built
                .error
                .unwrap_or_else(|| "clean build failed".to_string());
            self.refuse_job(job_id, RefusalReason::Build, reason_msg)?;
            return Ok(self.state.jobs[job_id].clone());
        }

        let artifact_hash = built.artifact_hash.ok_or_else(|| {
            BenchError::PackContract("build returned ok=true with no artifact hash".to_string())
        })?;

        // Check for non-reproducible build if this commit was built earlier with a different hash.
        if let Some(prev) = self
            .state
            .artifacts
            .values()
            .find(|a| a.commit_hash == job.commit_hash && a.hash != artifact_hash)
        {
            self.state.alerts.push(format!(
                "non_reproducible_build: commit {} produced {} previously and {} now",
                job.commit_hash, prev.hash, artifact_hash
            ));
        }

        // Permanent ceiling mark (M0-T05): mark commit AND artifact hash forever.
        let is_ceiling = job.use_kind == BuildUse::Ceiling;
        if is_ceiling {
            self.state
                .never_exact_commits
                .insert(job.commit_hash.clone());
            self.state
                .never_exact_artifacts
                .insert(artifact_hash.clone());
        } else if matches!(
            job.use_kind,
            BuildUse::Candidate | BuildUse::Stack | BuildUse::Release
        ) && self
            .check_not_marked_ceiling(Some(&job.commit_hash), Some(&artifact_hash))
            .is_err()
        {
            self.refuse_job(
                job_id,
                RefusalReason::MarkedCeiling,
                format!(
                    "artifact '{artifact_hash}' is permanently marked never_exact from a ceiling build"
                ),
            )?;
            return Ok(self.state.jobs[job_id].clone());
        }

        let artifact_rec = ArtifactRecord {
            hash: artifact_hash.clone(),
            commit_hash: job.commit_hash.clone(),
            use_kind: job.use_kind,
            exact: None,
            never_exact: is_ceiling
                || self.state.never_exact_artifacts.contains(&artifact_hash)
                || self.state.never_exact_commits.contains(&job.commit_hash),
            toolchain: built.toolchain,
            flags: built.flags,
            expected_path: built.expected_path.clone(),
            checks: None,
            built_at: Utc::now(),
        };
        self.state
            .artifacts
            .insert(artifact_hash.clone(), artifact_rec);
        if let Some(s) = self.state.series.get_mut(&job.series) {
            s.artifact = Some(artifact_hash.clone());
        }
        self.persist()?;

        // Transition Building -> Checking.
        self.transition_job(job_id, JobState::Checking)?;

        let check_result = self.run_correctness_gate(&job, &series, &artifact_hash, eval_agent)?;

        if let Some(rec) = self.state.artifacts.get_mut(&artifact_hash) {
            rec.exact = Some(check_result.exact);
            rec.checks = Some(check_result.details.clone());
        }
        self.persist()?;

        // Candidates, stacks, and releases require exactness; ceiling and trace are recorded but not gated.
        if matches!(
            job.use_kind,
            BuildUse::Candidate | BuildUse::Stack | BuildUse::Release
        ) && !check_result.exact
        {
            self.refuse_job(job_id, RefusalReason::Exactness, check_result.summary)?;
            return Ok(self.state.jobs[job_id].clone());
        }

        // Upload pinned copy to evaluator (verified by hash on evaluator) and mark job Ready.
        let series_updated = self.state.series[&job.series].clone();
        self.prepare_job_arms_and_ready(
            job_id,
            &series_updated,
            &artifact_hash,
            built.expected_path,
            eval_agent,
        )?;

        Ok(self.state.jobs[job_id].clone())
    }

    fn prepare_job_arms_and_ready(
        &mut self,
        job_id: &str,
        series: &SeriesRecord,
        artifact_hash: &str,
        expected_path: Option<String>,
        eval_agent: &EvalAgent,
    ) -> Result<()> {
        // Upload both base and candidate/third-arm artifacts to evaluator by hash.
        if self.artifact_dir(&series.base_artifact).exists() {
            eval_agent.put_from_dir(
                &series.base_artifact,
                &self.artifact_dir(&series.base_artifact),
            )?;
        }
        eval_agent.put_from_dir(artifact_hash, &self.artifact_dir(artifact_hash))?;

        let (arms, run_order) = match series.use_kind {
            BuildUse::Trace => (
                vec![ArmSpec {
                    name: "c".to_string(),
                    role: ArmRole::Trace,
                    artifact: artifact_hash.to_string(),
                    expected_path,
                }],
                vec!["c".to_string()],
            ),
            other => {
                let third_role = match other {
                    BuildUse::Ceiling => ArmRole::Ceiling,
                    BuildUse::Panel => ArmRole::Panel,
                    BuildUse::Base => ArmRole::Copy,
                    _ => ArmRole::Candidate,
                };
                let arms = vec![
                    ArmSpec {
                        name: "a".to_string(),
                        role: ArmRole::Base,
                        artifact: series.base_artifact.clone(),
                        expected_path: series.base_expected_path.clone(),
                    },
                    ArmSpec {
                        name: "b".to_string(),
                        role: ArmRole::Copy,
                        artifact: series.base_artifact.clone(),
                        expected_path: series.base_expected_path.clone(),
                    },
                    ArmSpec {
                        name: "c".to_string(),
                        role: third_role,
                        artifact: artifact_hash.to_string(),
                        expected_path,
                    },
                ];
                let order = build_d20_order(self.pack.protocol.rounds, self.pack.protocol.lead_in)?;
                (arms, order)
            }
        };

        {
            let job = self
                .state
                .jobs
                .get_mut(job_id)
                .ok_or_else(|| BenchError::JobNotFound(job_id.to_string()))?;
            job.arms = Some(arms);
            job.run_order = Some(run_order);
        }
        self.transition_job(job_id, JobState::Ready)?;
        Ok(())
    }

    /// Compute effective priority with ageing: +1 level per whole hour waited, floored at 1.
    /// Level 6 (idle work) never ages (04-measuring-service.md §4.1).
    pub fn effective_priority(job: &JobRecord, now: DateTime<Utc>) -> u8 {
        if job.priority >= 6 {
            return 6;
        }
        let waited_hours = (now - job.created_at).num_hours().max(0);
        let aged = (job.priority as i64 - waited_hours).max(1);
        aged as u8
    }

    /// Select the next `Ready` job in queue order: lowest effective priority, then oldest `created_at`.
    pub fn next_ready_job(&self, now: DateTime<Utc>) -> Option<&JobRecord> {
        if self.state.queue_held {
            return None;
        }
        self.state
            .jobs
            .values()
            .filter(|j| j.state == JobState::Ready)
            .min_by(|a, b| {
                let pa = Self::effective_priority(a, now);
                let pb = Self::effective_priority(b, now);
                pa.cmp(&pb)
                    .then_with(|| a.created_at.cmp(&b.created_at))
                    .then_with(|| a.id.cmp(&b.id))
            })
    }

    /// Build the `EvalJobSpec` for a `Ready` job.
    pub fn build_eval_spec(&self, job_id: &str) -> Result<EvalJobSpec> {
        let job = self
            .state
            .jobs
            .get(job_id)
            .ok_or_else(|| BenchError::JobNotFound(job_id.to_string()))?;
        let series =
            self.state.series.get(&job.series).ok_or_else(|| {
                BenchError::InvalidJob(format!("missing series '{}'", job.series))
            })?;
        let arms = job
            .arms
            .clone()
            .ok_or_else(|| BenchError::InvalidJob(format!("job '{job_id}' has no pinned arms")))?;
        let run_order = job
            .run_order
            .clone()
            .ok_or_else(|| BenchError::InvalidJob(format!("job '{job_id}' has no run_order")))?;

        Ok(EvalJobSpec {
            v: 1,
            job_id: job.id.clone(),
            evaluator_id: job.evaluator_id.clone(),
            pack_dir: self.pack_dir.clone(),
            run_cmd: self.pack.run.cmd.clone(),
            protocol: self.pack.protocol.clone(),
            arms,
            run_order,
            trace_counter: series.trace_counter.clone(),
            run_timeout_s: self.pack.run.timeout_s,
            device_file: job.device_file.clone(),
            foreign_pid_file: job.foreign_pid_file.clone(),
            poll_interval_ms: job.poll_interval_ms,
        })
    }

    /// Dispatch a `Ready` job to `eval_agent` detached (`Ready -> Running`).
    pub fn dispatch_ready_job_detached(
        &mut self,
        job_id: &str,
        eval_agent: &EvalAgent,
    ) -> Result<JobRecord> {
        let spec = self.build_eval_spec(job_id)?;
        // Transition to Running and persist BEFORE launching on evaluator so crash recovery finds it.
        self.transition_job(job_id, JobState::Running)?;
        if let Some(job) = self.state.jobs.get_mut(job_id) {
            job.started_at = Some(Utc::now());
        }
        self.persist()?;

        eval_agent.start_detached(&spec)?;
        Ok(self.state.jobs[job_id].clone())
    }

    /// Execute a `Ready` job synchronously through `eval_agent`, collect trials, and finalize state.
    pub fn run_ready_job_sync(
        &mut self,
        job_id: &str,
        eval_agent: &EvalAgent,
    ) -> Result<JobRecord> {
        let spec = self.build_eval_spec(job_id)?;
        self.transition_job(job_id, JobState::Running)?;
        if let Some(job) = self.state.jobs.get_mut(job_id) {
            job.started_at = Some(Utc::now());
        }
        self.persist()?;

        let (_existed, _) = eval_agent.register_job(&spec)?;
        let collected = eval_agent.execute_job_sync(job_id)?;
        self.apply_collected_result(job_id, collected, eval_agent)?;
        Ok(self.state.jobs[job_id].clone())
    }

    /// Reconcile every unfinished job after a supervisor crash/restart (04-measuring-service.md §7, M0-T07).
    ///
    /// - `building` / `checking` -> delete half-written build dir, return to `queued`.
    /// - `running` -> look up by job id on `eval_agent`:
    ///   - `waiting` / `running` -> adopt (keep `running`)
    ///   - `finished` -> collect all trials, finalize `done` (or `void` if faulted), `forget`
    ///   - `absent` -> mark any prior trials `interrupted`, return to `ready` (keeping `created_at`)
    ///   - `failed` -> collect partial trials marked `interrupted`, mark `void(missing_trial)`, queue replacement
    pub fn reconcile(&mut self, eval_agent: &EvalAgent) -> Result<ReconcileReport> {
        let mut report = ReconcileReport::default();
        let unfinished: Vec<(String, JobState)> = self
            .state
            .jobs
            .values()
            .filter(|j| !j.state.is_terminal())
            .map(|j| (j.id.clone(), j.state))
            .collect();

        for (job_id, state) in unfinished {
            match state {
                JobState::Building | JobState::Checking => {
                    let build_dir = self.home_dir.join("build").join(&job_id);
                    let _ = remove_tree_force(&build_dir);
                    self.transition_job(&job_id, JobState::Queued)?;
                    report
                        .actions
                        .insert(job_id, ReconcileAction::ResetToQueued);
                }
                JobState::Running => {
                    let status = match eval_agent.status(&job_id) {
                        Ok(s) => s,
                        Err(_) => {
                            self.state.queue_held = true;
                            report.queue_held = true;
                            report
                                .actions
                                .insert(job_id, ReconcileAction::HeldEvaluatorUnreachable);
                            continue;
                        }
                    };

                    match status.status {
                        EvalJobStatus::Waiting | EvalJobStatus::Running => {
                            report.actions.insert(job_id, ReconcileAction::Adopted);
                        }
                        EvalJobStatus::Finished => {
                            let collected = eval_agent.collect(&job_id)?;
                            self.apply_collected_result(&job_id, collected, eval_agent)?;
                            report.actions.insert(job_id, ReconcileAction::Collected);
                        }
                        EvalJobStatus::Absent => {
                            // Mark any prior trials for this job id interrupted so they never enter verdicts.
                            for t in &mut self.state.trials {
                                if t.job == job_id {
                                    t.interrupted = true;
                                }
                            }
                            self.transition_job(&job_id, JobState::Ready)?;
                            report.actions.insert(job_id, ReconcileAction::Resubmitted);
                        }
                        EvalJobStatus::Failed => {
                            let mut collected = eval_agent.collect(&job_id)?;
                            for t in &mut collected.trials {
                                t.interrupted = true;
                            }
                            collected.fault = Some(VoidReason::MissingTrial);
                            if collected.detail.is_none() {
                                collected.detail =
                                    Some("job failed part-way on evaluator".to_string());
                            }
                            self.apply_collected_result(&job_id, collected, eval_agent)?;
                            report
                                .actions
                                .insert(job_id, ReconcileAction::FailedPartWay);
                        }
                    }
                }
                JobState::Queued
                | JobState::Ready
                | JobState::Done
                | JobState::Refused
                | JobState::Void => {}
            }
        }

        if !report.queue_held {
            self.state.queue_held = false;
        }
        self.persist()?;
        Ok(report)
    }

    /// Collect and finalize a finished job from the evaluator (used after adopting a running job).
    pub fn collect_finished_job(
        &mut self,
        job_id: &str,
        eval_agent: &EvalAgent,
    ) -> Result<JobRecord> {
        let collected = eval_agent.collect(job_id)?;
        self.apply_collected_result(job_id, collected, eval_agent)?;
        Ok(self.state.jobs[job_id].clone())
    }

    /// Return ONLY trials eligible for `judge(trials, plan)`:
    /// counted (`!lead_in`), non-interrupted (`!interrupted`), from jobs in state `Done`.
    pub fn verdict_eligible_trials(&self, series_id: &str) -> Vec<TrialRecord> {
        let done_jobs: BTreeSet<&str> = self
            .state
            .jobs
            .values()
            .filter(|j| j.series == series_id && j.state == JobState::Done)
            .map(|j| j.id.as_str())
            .collect();

        self.state
            .trials
            .iter()
            .filter(|t| done_jobs.contains(t.job.as_str()) && !t.lead_in && !t.interrupted)
            .cloned()
            .collect()
    }

    /// Query all stored trials for a job (including lead-in, void, and interrupted trials, D10).
    pub fn trials_for_job(&self, job_id: &str) -> Vec<TrialRecord> {
        self.state
            .trials
            .iter()
            .filter(|t| t.job == job_id)
            .cloned()
            .collect()
    }

    /// Strict job state transition helper enforcing 02-data-model.md §10.1.
    pub fn transition_job(&mut self, job_id: &str, next: JobState) -> Result<()> {
        let job = self
            .state
            .jobs
            .get_mut(job_id)
            .ok_or_else(|| BenchError::JobNotFound(job_id.to_string()))?;
        if !job.state.can_transition_to(next) {
            return Err(BenchError::InvalidTransition {
                from: job.state,
                to: next,
            });
        }
        job.state = next;
        if next.is_terminal() {
            job.ended_at = Some(Utc::now());
        }
        self.persist()?;
        Ok(())
    }

    fn refuse_job(&mut self, job_id: &str, reason: RefusalReason, detail: String) -> Result<()> {
        {
            let job = self
                .state
                .jobs
                .get_mut(job_id)
                .ok_or_else(|| BenchError::JobNotFound(job_id.to_string()))?;
            if !job.state.can_transition_to(JobState::Refused) {
                return Err(BenchError::InvalidTransition {
                    from: job.state,
                    to: JobState::Refused,
                });
            }
            job.state = JobState::Refused;
            job.refusal = Some(reason);
            job.detail = Some(detail);
            job.ended_at = Some(Utc::now());
        }
        self.persist()?;
        Ok(())
    }

    fn apply_collected_result(
        &mut self,
        job_id: &str,
        collected: EvalCollectResult,
        eval_agent: &EvalAgent,
    ) -> Result<()> {
        // Store every raw trial (D10), avoiding duplicates on repeated collect.
        let existing_keys: BTreeSet<(String, u32)> = self
            .state
            .trials
            .iter()
            .map(|t| (t.job.clone(), t.index))
            .collect();
        for trial in collected.trials {
            if !existing_keys.contains(&(trial.job.clone(), trial.index)) {
                self.state.trials.push(trial);
            }
        }

        if collected.timed_output_wrong {
            self.state.alerts.push(format!(
                "timed_output_wrong: job {job_id} passed check but failed timed output"
            ));
        }

        let (
            series_id,
            priority,
            device_file,
            foreign_pid_file,
            poll_ms,
            commit_hash,
            base_commit,
            use_kind,
            evaluator_id,
        ) = {
            let job = self
                .state
                .jobs
                .get_mut(job_id)
                .ok_or_else(|| BenchError::JobNotFound(job_id.to_string()))?;
            job.wait_s = Some(collected.wait_s);
            job.held_s = Some(collected.held_s);
            job.foreign_seen = collected.foreign_seen;
            job.raw_hash = Some(collected.result_hash);
            job.detail = collected.detail;

            if let Some(void_reason) = collected.fault {
                if !job.state.can_transition_to(JobState::Void) {
                    return Err(BenchError::InvalidTransition {
                        from: job.state,
                        to: JobState::Void,
                    });
                }
                job.state = JobState::Void;
                job.void_reason = Some(void_reason);
                job.ended_at = Some(Utc::now());
            } else {
                if !job.state.can_transition_to(JobState::Done) {
                    return Err(BenchError::InvalidTransition {
                        from: job.state,
                        to: JobState::Done,
                    });
                }
                job.state = JobState::Done;
                job.ended_at = Some(Utc::now());
            }

            (
                job.series.clone(),
                job.priority,
                job.device_file.clone(),
                job.foreign_pid_file.clone(),
                job.poll_interval_ms,
                job.commit_hash.clone(),
                job.base_commit.clone(),
                job.use_kind,
                job.evaluator_id.clone(),
            )
        };

        // Handle consecutive void counter and automatic replacement (04-measuring-service.md §6.4).
        let is_void = self.state.jobs[job_id].state == JobState::Void;
        if is_void {
            let should_replace = if let Some(s) = self.state.series.get_mut(&series_id) {
                s.consecutive_voids += 1;
                if s.consecutive_voids >= 2 {
                    self.state.alerts.push(format!(
                        "consecutive_voids: series {series_id} hit {} void jobs in a row; stopped replacing",
                        s.consecutive_voids
                    ));
                    false
                } else {
                    true
                }
            } else {
                false
            };

            if should_replace {
                let replacement_id = format!("j{}", self.state.next_job_seq);
                self.state.next_job_seq += 1;
                let now = Utc::now();
                let arms = self.state.jobs[job_id].arms.clone();
                let run_order = self.state.jobs[job_id].run_order.clone();
                let replacement = JobRecord {
                    id: replacement_id.clone(),
                    series: series_id,
                    state: JobState::Ready,
                    priority,
                    commit_hash,
                    base_commit,
                    use_kind,
                    arms,
                    run_order,
                    evaluator_id,
                    protocol_version: self.pack.protocol.version,
                    created_at: now,
                    started_at: None,
                    ended_at: None,
                    wait_s: None,
                    held_s: None,
                    foreign_seen: Vec::new(),
                    refusal: None,
                    void_reason: None,
                    detail: Some(format!("replacement for void job {job_id}")),
                    raw_hash: None,
                    device_file,
                    foreign_pid_file,
                    poll_interval_ms: poll_ms,
                };
                self.state.jobs.insert(replacement_id, replacement);
            }
        } else if let Some(s) = self.state.series.get_mut(&series_id) {
            s.consecutive_voids = 0;
        }

        // Forget job files on evaluator once safely persisted in bench state.
        self.persist()?;
        let _ = eval_agent.forget(job_id);
        Ok(())
    }

    fn run_clean_build(
        &self,
        commit_hash: &str,
        work_root: &Path,
        switches_off: &[String],
    ) -> Result<CleanBuildOutcome> {
        let src_dir = work_root.join("src");
        let out_dir = work_root.join("out");
        let scratch_dir = work_root.join("scratch");
        fs::create_dir_all(&src_dir)?;
        fs::create_dir_all(&out_dir)?;
        fs::create_dir_all(&scratch_dir)?;

        // Clean checkout from git commit via `git archive` (never from a leg's clone path!).
        export_clean_git_tree(&self.repo_dir, commit_hash, &src_dir, &scratch_dir)?;

        let env = build_step_env(&self.path_var, &scratch_dir, &self.pack_dir, None)?;
        let exe = self.pack_dir.join(&self.pack.build.cmd);
        let mut cmd = Command::new(&exe);
        cmd.arg(&src_dir).arg(&out_dir);
        for sw in switches_off {
            cmd.arg("--off").arg(sw);
        }
        cmd.current_dir(&scratch_dir)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::null());

        let output = run_command_with_timeout(cmd, self.pack.build.timeout_s)?;
        let code = output.status.code();

        if !matches!(code, Some(0) | Some(1)) {
            return Err(BenchError::PackContract(format!(
                "build exited with unexpected code {code:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            )));
        }

        let parsed: BuildOutput = serde_json::from_slice(&output.stdout).map_err(|e| {
            BenchError::PackContract(format!(
                "invalid build JSON (exit={code:?}): {e}; stdout={}",
                String::from_utf8_lossy(&output.stdout)
            ))
        })?;
        if parsed.v != 1 {
            return Err(BenchError::PackContract(format!(
                "unsupported build output version {}",
                parsed.v
            )));
        }

        if code == Some(1) || !parsed.ok {
            return Ok(CleanBuildOutcome {
                ok: false,
                artifact_hash: None,
                toolchain: parsed.toolchain.unwrap_or_else(|| "unknown".to_string()),
                flags: parsed.flags.unwrap_or_else(|| "release".to_string()),
                expected_path: parsed.expected_path,
                error: parsed
                    .error
                    .or_else(|| Some(String::from_utf8_lossy(&output.stderr).trim().to_string())),
            });
        }

        // Hash the whole build output directory and pin our own read-only copy.
        let artifact_hash = compute_artifact_hash(&out_dir)?;
        let pinned_dir = self.artifact_dir(&artifact_hash);
        if !pinned_dir.exists() {
            let staging = self.home_dir.join("artifacts").join(format!(
                ".staging-{artifact_hash}-{}-{}",
                std::process::id(),
                Utc::now().timestamp_nanos_opt().unwrap_or(0)
            ));
            copy_dir_writable(&out_dir, &staging)?;
            if fs::rename(&staging, &pinned_dir).is_err() {
                let _ = remove_tree_force(&staging);
                if !pinned_dir.exists() {
                    return Err(BenchError::Io(std::io::Error::other(
                        "failed to move pinned artifact into store",
                    )));
                }
            } else {
                set_tree_readonly(&pinned_dir)?;
            }
        }

        Ok(CleanBuildOutcome {
            ok: true,
            artifact_hash: Some(artifact_hash),
            toolchain: parsed.toolchain.unwrap_or_else(|| "unknown".to_string()),
            flags: parsed.flags.unwrap_or_else(|| "release".to_string()),
            expected_path: parsed.expected_path,
            error: None,
        })
    }

    fn run_correctness_gate(
        &self,
        job: &JobRecord,
        series: &SeriesRecord,
        artifact_hash: &str,
        eval_agent: &EvalAgent,
    ) -> Result<CheckGateOutcome> {
        // Hold evaluator lock ONLY when pack.check.needs == Evaluator (03-pack-interface.md §3).
        let _lock_guard = if self.pack.check.needs == StepNeeds::Evaluator {
            Some(eval_agent.acquire_lock()?)
        } else {
            None
        };

        let pinned_dir = self.artifact_dir(artifact_hash);
        let full = self.invoke_check(&pinned_dir, None, None)?;
        let mut exact = full.exact;
        let mut summary = if full.exact {
            "exact".to_string()
        } else {
            match full.first_difference {
                Some(idx) => format!("output {idx} differs"),
                None => "output is not exact".to_string(),
            }
        };

        let mut switch_off_ok: Option<bool> = None;
        let mut forced_on_ok: Option<bool> = None;

        // If candidate sits behind a switch, check `build --off <switch>` + `check --equals <base>`.
        if exact
            && matches!(
                job.use_kind,
                BuildUse::Candidate | BuildUse::Stack | BuildUse::Release
            )
        {
            if let Some(ref sw) = series.switch {
                let off_work = self.home_dir.join("build").join(format!("{}-off", job.id));
                let _ = remove_tree_force(&off_work);
                let off_build =
                    self.run_clean_build(&job.commit_hash, &off_work, std::slice::from_ref(sw))?;
                let _ = remove_tree_force(&off_work);

                if !off_build.ok {
                    exact = false;
                    switch_off_ok = Some(false);
                    summary = format!("build --off {sw} failed");
                } else if let Some(off_hash) = off_build.artifact_hash {
                    let base_dir = self.artifact_dir(&series.base_artifact);
                    let eq =
                        self.invoke_check(&self.artifact_dir(&off_hash), None, Some(&base_dir))?;
                    switch_off_ok = Some(eq.exact);
                    if !eq.exact {
                        exact = false;
                        summary = format!("build --off {sw} does not equal base");
                    }
                }

                if exact && series.force_check {
                    let forced = self.invoke_check(&pinned_dir, Some(sw), None)?;
                    forced_on_ok = Some(forced.exact);
                    if !forced.exact {
                        exact = false;
                        summary = format!("check --force {sw} failed");
                    }
                }
            }
        }

        let details = serde_json::json!({
            "full": full.exact,
            "checked": full.checked,
            "first_difference": full.first_difference,
            "path": full.path,
            "switch_off_equals_base": switch_off_ok,
            "forced_on": forced_on_ok,
        });

        Ok(CheckGateOutcome {
            exact,
            summary,
            details,
        })
    }

    fn invoke_check(
        &self,
        artifact_dir: &Path,
        force_switch: Option<&str>,
        equals_base_dir: Option<&Path>,
    ) -> Result<CheckOutput> {
        let scratch = ScratchDir::new("check")?;
        let env = build_step_env(&self.path_var, scratch.path(), &self.pack_dir, None)?;
        let exe = self.pack_dir.join(&self.pack.check.cmd);
        let mut cmd = Command::new(&exe);
        cmd.arg(artifact_dir);
        if let Some(sw) = force_switch {
            cmd.arg("--force").arg(sw);
        }
        if let Some(base) = equals_base_dir {
            cmd.arg("--equals").arg(base);
        }
        cmd.current_dir(scratch.path())
            .env_clear()
            .envs(&env)
            .stdin(Stdio::null());

        let output = run_command_with_timeout(cmd, self.pack.check.timeout_s)?;
        let code = output.status.code();
        if !matches!(code, Some(0) | Some(1)) {
            return Err(BenchError::PackContract(format!(
                "check exited with unexpected code {code:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            )));
        }

        let parsed: CheckOutput = serde_json::from_slice(&output.stdout).map_err(|e| {
            BenchError::PackContract(format!(
                "invalid check JSON (exit={code:?}): {e}; stdout={}",
                String::from_utf8_lossy(&output.stdout)
            ))
        })?;
        if parsed.v != 1 {
            return Err(BenchError::PackContract(format!(
                "unsupported check output version {}",
                parsed.v
            )));
        }
        Ok(parsed)
    }
}

struct CleanBuildOutcome {
    ok: bool,
    artifact_hash: Option<String>,
    toolchain: String,
    flags: String,
    expected_path: Option<String>,
    error: Option<String>,
}

struct CheckGateOutcome {
    exact: bool,
    summary: String,
    details: serde_json::Value,
}

fn verify_git_commit(repo_dir: &Path, commit: &str) -> Result<()> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .arg("rev-parse")
        .arg("--verify")
        .arg(format!("{commit}^{{commit}}"))
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(BenchError::Git(format!(
            "commit '{commit}' not found in repo: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

/// Inspect `git diff --raw --no-renames -z <base> <commit>` and return any disallowed paths or symlinks.
fn check_editable_diff(
    repo_dir: &Path,
    base_commit: &str,
    commit: &str,
    editable_patterns: &[String],
) -> Result<Vec<String>> {
    if base_commit == commit {
        return Ok(Vec::new());
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .arg("diff")
        .arg("--raw")
        .arg("--no-renames")
        .arg("-z")
        .arg(base_commit)
        .arg(commit)
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(BenchError::Git(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }

    let mut disallowed = Vec::new();
    let parts: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
    let mut i = 0;
    while i + 1 < parts.len() {
        let meta = String::from_utf8_lossy(parts[i]);
        let path = String::from_utf8_lossy(parts[i + 1]).into_owned();
        i += 2;
        if meta.is_empty() || path.is_empty() {
            continue;
        }
        // Raw line format: ":<old-mode> <new-mode> <old-sha> <new-sha> <status>"
        let fields: Vec<&str> = meta.trim_start_matches(':').split_whitespace().collect();
        let new_mode = fields.get(1).copied().unwrap_or("");
        if new_mode == "120000" {
            disallowed.push(format!("{path} (symlink not allowed)"));
            continue;
        }
        if !matches_editable_patterns(&path, editable_patterns) {
            disallowed.push(path);
        }
    }
    Ok(disallowed)
}

/// Export a commit into `dst_dir` cleanly using `git archive` + `tar -xf` (never touches a clone).
fn export_clean_git_tree(
    repo_dir: &Path,
    commit: &str,
    dst_dir: &Path,
    scratch_dir: &Path,
) -> Result<()> {
    let tar_path = scratch_dir.join("tree.tar");
    let archive_out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .arg("archive")
        .arg("--format=tar")
        .arg("-o")
        .arg(&tar_path)
        .arg(commit)
        .stdin(Stdio::null())
        .output()?;
    if !archive_out.status.success() {
        return Err(BenchError::Git(format!(
            "git archive failed for '{commit}': {}",
            String::from_utf8_lossy(&archive_out.stderr).trim()
        )));
    }

    let tar_out = Command::new("tar")
        .arg("-xf")
        .arg(&tar_path)
        .arg("-C")
        .arg(dst_dir)
        .stdin(Stdio::null())
        .output()?;
    let _ = fs::remove_file(&tar_path);
    if !tar_out.status.success() {
        return Err(BenchError::Git(format!(
            "tar extract failed for '{commit}': {}",
            String::from_utf8_lossy(&tar_out.stderr).trim()
        )));
    }
    Ok(())
}

fn run_command_with_timeout(
    mut cmd: Command,
    timeout_s: Option<u64>,
) -> Result<std::process::Output> {
    let scratch = ScratchDir::new("cmd")?;
    let stdout_path = scratch.path().join("stdout");
    let stderr_path = scratch.path().join("stderr");
    let stdout_file = File::create(&stdout_path)?;
    let stderr_file = File::create(&stderr_path)?;

    cmd.stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd.spawn()?;
    let child_pid = child.id();
    let start = Instant::now();
    let limit = timeout_s.map(Duration::from_secs);

    let status = loop {
        match child.try_wait()? {
            Some(s) => break s,
            None => {
                if let Some(lim) = limit {
                    if start.elapsed() > lim {
                        crate::common::terminate_own_process_group(child_pid, 200);
                        let s = child.wait()?;
                        break s;
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };

    let stdout = fs::read(&stdout_path).unwrap_or_default();
    let stderr = fs::read(&stderr_path).unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}
