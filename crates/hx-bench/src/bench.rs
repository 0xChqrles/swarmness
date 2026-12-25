//! Measuring service (`bench`): clean-tree git builds, editable-path enforcement,
//! artifact pinning, correctness gate, permanent `never_exact` ceiling marks,
//! priority queue with ageing, job state machine, and crash reconciliation by job id.

use crate::common::{
    atomic_write_json, build_d20_order, build_step_env, compute_artifact_hash, copy_dir_writable,
    default_safe_path, is_valid_git_sha40, matches_editable_patterns, remove_tree_force,
    set_tree_readonly, truncate_str_chars, ArmRole, ArmSpec, BenchError, BuildUse, ForeignSighting,
    JobState, PackConfig, RefusalReason, Result, ScoreDirection, ScratchDir, StepNeeds,
    TrialRecord, VoidReason,
};
use crate::eval_agent::{
    DeviceProbe, DeviceState, EvalAgent, EvalCollectResult, EvalJobSpec, EvalJobStatus,
    FileDeviceProbe, PackDeviceProbe,
};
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
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub leg: Option<String>,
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
    #[serde(default)]
    pub base_ids: BTreeMap<String, String>,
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

/// Verdict evaluated by `hx_judge::judge` and recorded in `hx_core::Ledger`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluatedVerdict {
    pub id: String,
    pub series_id: String,
    pub judge_lock: String,
    pub verdict: hx_judge::Verdict,
}

/// Result of running a complete `hx measure --wait` series to its verdict / price / trace.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MeasureSeriesResult {
    Refused {
        job_id: String,
        series_id: String,
        reason: RefusalReason,
        detail: String,
    },
    Candidate {
        series_id: String,
        artifact: String,
        looks: Vec<EvaluatedVerdict>,
        final_verdict: Box<EvaluatedVerdict>,
    },
    Ceiling {
        series_id: String,
        artifact: String,
        claim_id: String,
        mean: f64,
        se: f64,
        jobs: Vec<String>,
        spread_provisional: bool,
    },
    Trace {
        series_id: String,
        job_id: String,
        artifact: String,
        trial_count: usize,
    },
    Voided {
        series_id: String,
        reason: String,
    },
}

/// One item returned by the pack's `./official read` (`03-pack-interface.md` §5.4).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfficialItem {
    pub id: String,
    pub tree: String,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub filed_at: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub scored_at: Option<String>,
    #[serde(default)]
    pub ours: Option<bool>,
    #[serde(default)]
    pub mechanism: Option<String>,
    #[serde(default)]
    pub conditions: Option<serde_json::Value>,
}

/// Parsed response from the pack's `./official read` (`03-pack-interface.md` §5.4).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfficialReadOutput {
    pub v: u32,
    #[serde(default)]
    pub none: bool,
    #[serde(default)]
    pub bar: Option<f64>,
    #[serde(default)]
    pub step: Option<f64>,
    #[serde(default)]
    pub in_flight: Option<u64>,
    #[serde(default)]
    pub queue: Option<u64>,
    #[serde(default)]
    pub items: Vec<OfficialItem>,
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

/// Measuring service coordinating clean builds, pinning, exactness, queue, recovery,
/// `hx_core::Ledger`, and `hx_judge`.
pub struct BenchService {
    home_dir: PathBuf,
    pack_dir: PathBuf,
    core_pack: hx_core::Pack,
    pack: PackConfig,
    ledger: hx_core::Ledger,
    repo_dir: PathBuf,
    path_var: String,
    state: BenchState,
}

impl BenchService {
    /// Open or initialize a `BenchService` at `$HX_HOME`, loading `hx_core::Pack`,
    /// opening `hx_core::Ledger`, and hydrating persisted state.
    pub fn open(
        home_dir: impl Into<PathBuf>,
        pack_dir: impl Into<PathBuf>,
        repo_dir: impl Into<PathBuf>,
    ) -> Result<Self> {
        let home_dir = home_dir.into();
        let pack_dir_in = pack_dir.into();
        let repo_dir = repo_dir.into();
        let core_pack = hx_core::Pack::load(&pack_dir_in, None)
            .map_err(|e| BenchError::InvalidPack(e.to_string()))?;
        let pack_dir = core_pack.dir.clone();
        let pack = PackConfig::from_core_pack(&core_pack)?;

        fs::create_dir_all(home_dir.join("artifacts"))?;
        fs::create_dir_all(home_dir.join("build"))?;

        let mut ledger = hx_core::Ledger::open(&home_dir)?;
        if ledger.get_state("ledger")?.is_none() {
            ledger.append(
                "ledger.opened",
                "supervisor",
                serde_json::json!({
                    "pack": core_pack.manifest.pack.name,
                    "schema": 1,
                }),
            )?;
        }

        let need_pack_loaded = match ledger.get_state("pack")? {
            Some(prev) => {
                prev.get("pack_hash").and_then(|v| v.as_str()) != Some(core_pack.pack_hash.as_str())
                    || prev.get("judge_lock").and_then(|v| v.as_str())
                        != Some(core_pack.judge_lock.as_str())
            }
            None => true,
        };
        if need_pack_loaded {
            let raw_pack_toml = fs::read(pack_dir.join("pack.toml"))?;
            let config_blob = ledger.store_blob(&raw_pack_toml)?;
            ledger.append(
                "pack.loaded",
                "bench",
                serde_json::json!({
                    "pack_hash": core_pack.pack_hash,
                    "protocol_version": core_pack.manifest.protocol.version as i64,
                    "config": config_blob,
                    "judge_kind": core_pack.judge_kind,
                    "judge_lock": core_pack.judge_lock,
                }),
            )?;
        }

        let state_path = home_dir.join("bench_state.json");
        let mut state = if state_path.exists() {
            serde_json::from_str(&fs::read_to_string(&state_path)?)?
        } else {
            BenchState {
                next_series_seq: 1,
                next_job_seq: 1,
                ..BenchState::default()
            }
        };

        // Hydrate permanent `never_exact` ceiling marks from Ledger (truth).
        for (h, c) in ledger.never_exact_entries()? {
            state.never_exact_artifacts.insert(h);
            state.never_exact_commits.insert(c);
        }

        // Hydrate `base_ids` from SQLite `base` table so restarts and promoted bases stay in sync.
        {
            let mut stmt = ledger
                .connection()
                .prepare("SELECT commit_hash, id FROM base ORDER BY rowid ASC")
                .map_err(hx_core::HxCoreError::from)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(hx_core::HxCoreError::from)?;
            for row in rows {
                let (commit, id) = row.map_err(hx_core::HxCoreError::from)?;
                state.base_ids.insert(commit, id);
            }
        }

        Ok(Self {
            home_dir,
            pack_dir,
            core_pack,
            pack,
            ledger,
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

    pub fn core_pack(&self) -> &hx_core::Pack {
        &self.core_pack
    }

    pub fn ledger(&self) -> &hx_core::Ledger {
        &self.ledger
    }

    pub fn ledger_mut(&mut self) -> &mut hx_core::Ledger {
        &mut self.ledger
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

    /// Register a newly promoted base (e.g. from `stacks::confirm_stack`) so `BenchService`
    /// resolves its `base_id` immediately without requiring a reopen.
    pub fn register_promoted_base(&mut self, commit_hash: &str, base_id: &str) -> Result<()> {
        let canonical = verify_git_commit(&self.repo_dir, commit_hash)
            .unwrap_or_else(|_| commit_hash.to_string());
        self.state
            .base_ids
            .insert(canonical.clone(), base_id.to_string());
        if canonical != commit_hash {
            self.state
                .base_ids
                .insert(commit_hash.to_string(), base_id.to_string());
        }
        self.persist()?;
        Ok(())
    }

    /// Resolve a `base_id` for `base_commit` from in-memory state or SQLite `base` table.
    fn resolve_base_id(&mut self, base_commit: &str) -> Result<Option<String>> {
        if let Some(id) = self.state.base_ids.get(base_commit) {
            return Ok(Some(id.clone()));
        }
        let found: Option<String> = {
            let mut stmt = self
                .ledger
                .connection()
                .prepare("SELECT id FROM base WHERE commit_hash = ?1 ORDER BY rowid DESC LIMIT 1")
                .map_err(hx_core::HxCoreError::from)?;
            let mut rows = stmt
                .query([base_commit])
                .map_err(hx_core::HxCoreError::from)?;
            if let Some(row) = rows.next().map_err(hx_core::HxCoreError::from)? {
                Some(
                    row.get::<_, String>(0)
                        .map_err(hx_core::HxCoreError::from)?,
                )
            } else {
                None
            }
        };
        if let Some(ref id) = found {
            self.state
                .base_ids
                .insert(base_commit.to_string(), id.clone());
        }
        Ok(found)
    }

    /// Orient trial scores according to `pack.score_direction` so `hx-judge` always receives
    /// "higher is better" scores (03-pack-interface.md §2.3).
    fn orient_trials(&self, mut trials: Vec<hx_judge::TrialInput>) -> Vec<hx_judge::TrialInput> {
        if self.pack.pack.score_direction == ScoreDirection::Lower {
            for t in &mut trials {
                t.score = self.pack.pack.score_direction.orient_score(t.score);
            }
        }
        trials
    }

    /// Orient null history diffs according to `pack.score_direction`.
    fn oriented_null_history(&self, evaluator_id: &str, proto: i64) -> Result<Vec<f64>> {
        let mut diffs = self.ledger.null_history(evaluator_id, proto)?;
        if self.pack.pack.score_direction == ScoreDirection::Lower {
            for d in &mut diffs {
                *d = -*d;
            }
        }
        Ok(diffs)
    }

    /// Enforce permanent `never_exact` ceiling mark for candidate, stack, or release inputs (M0-T05),
    /// checking both in-memory state and `hx_core::Ledger` (truth) on commit and artifact hash.
    pub fn check_not_marked_ceiling(
        &self,
        commit: Option<&str>,
        artifact: Option<&str>,
    ) -> std::result::Result<(), RefusalReason> {
        if let Some(c) = commit {
            if self.state.never_exact_commits.contains(c)
                || self.ledger.is_never_exact(c).unwrap_or(false)
            {
                return Err(RefusalReason::MarkedCeiling);
            }
        }
        if let Some(a) = artifact {
            if self.state.never_exact_artifacts.contains(a)
                || self.ledger.is_never_exact(a).unwrap_or(false)
            {
                return Err(RefusalReason::MarkedCeiling);
            }
        }
        Ok(())
    }

    /// Build, pin, record in `Ledger`, and upload a base commit so series can reference it.
    pub fn prepare_base(
        &mut self,
        commit_hash: &str,
        eval_agent: &EvalAgent,
    ) -> Result<ArtifactRecord> {
        self.prepare_base_with_lineage(commit_hash, "main", eval_agent)
    }

    /// Build, pin, record `artifact.built` + `artifact.checked` + `base.changed` in `Ledger`,
    /// and upload a base commit with an explicit lineage label.
    pub fn prepare_base_with_lineage(
        &mut self,
        commit_hash: &str,
        lineage: &str,
        eval_agent: &EvalAgent,
    ) -> Result<ArtifactRecord> {
        let canonical_commit = verify_git_commit(&self.repo_dir, commit_hash)?;
        if self
            .check_not_marked_ceiling(Some(&canonical_commit), None)
            .is_err()
        {
            return Err(BenchError::Refused(format!(
                "base commit '{canonical_commit}' is permanently marked never_exact"
            )));
        }
        let build_scratch = self.home_dir.join("build").join(format!(
            "base-{}",
            truncate_str_chars(&canonical_commit, 12)
        ));
        let _ = remove_tree_force(&build_scratch);
        let built = self.run_clean_build(&canonical_commit, &build_scratch, &[])?;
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
        if self
            .check_not_marked_ceiling(Some(&canonical_commit), Some(&hash))
            .is_err()
        {
            return Err(BenchError::Refused(format!(
                "base artifact '{hash}' is permanently marked never_exact"
            )));
        }
        eval_agent.put_from_dir(&hash, &self.artifact_dir(&hash))?;

        let mut built_data = serde_json::json!({
            "hash": hash,
            "commit": canonical_commit,
            "use": "base",
            "toolchain": built.toolchain,
            "flags": built.flags,
        });
        if let (Some(obj), Some(ref exp)) = (built_data.as_object_mut(), &built.expected_path) {
            obj.insert("expected_path".to_string(), serde_json::json!(exp));
        }
        self.ledger.append("artifact.built", "bench", built_data)?;
        self.ledger.append(
            "artifact.checked",
            "bench",
            serde_json::json!({
                "hash": hash,
                "exact": true,
                "checks": {"full": true},
            }),
        )?;

        if self.resolve_base_id(&canonical_commit)?.is_none() {
            let base_id = self.ledger.next_id("b")?;
            self.ledger.append(
                "base.changed",
                "bench",
                serde_json::json!({
                    "id": base_id,
                    "commit": canonical_commit,
                    "artifact": hash,
                    "origin": "public",
                    "lineage": lineage,
                    "class": "open",
                }),
            )?;
            self.state
                .base_ids
                .insert(canonical_commit.clone(), base_id);
        }

        let record = ArtifactRecord {
            hash: hash.clone(),
            commit_hash: canonical_commit,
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
    pub fn submit_measure(&mut self, mut req: MeasureRequest) -> Result<JobRecord> {
        if !(1..=6).contains(&req.priority) {
            return Err(BenchError::InvalidJob(format!(
                "priority must be in 1..=6, got {}",
                req.priority
            )));
        }

        // Canonicalize commits to full 40-hex SHAs so short SHAs / refs can never bypass
        // `never_exact` ceiling checks or `base_ids` lookups.
        let canonical_base = verify_git_commit(&self.repo_dir, &req.base_commit)?;
        let canonical_commit = verify_git_commit(&self.repo_dir, &req.commit_hash)?;
        req.base_commit = canonical_base;
        req.commit_hash = canonical_commit;

        // Allocate globally unique IDs from the Ledger (single source of truth).
        let series_id = self.ledger.next_id("s")?;
        let job_id = self.ledger.next_id("j")?;
        self.state.next_series_seq = self.state.next_series_seq.saturating_add(1);
        self.state.next_job_seq = self.state.next_job_seq.saturating_add(1);
        let now = Utc::now();

        let series = SeriesRecord {
            id: series_id.clone(),
            use_kind: req.use_kind,
            question: req.question.clone(),
            leg: req.leg.clone(),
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
                self.record_refused_job_in_ledger(&job.id)?;
                self.persist()?;
                return Ok(job);
            }
        }

        // 1. Validate every changed path is inside `pack.editable` BEFORE queueing (M0-T06).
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
            self.record_refused_job_in_ledger(&job.id)?;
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
            toolchain: built.toolchain.clone(),
            flags: built.flags.clone(),
            expected_path: built.expected_path.clone(),
            checks: None,
            built_at: Utc::now(),
        };
        let mut built_ev = serde_json::json!({
            "hash": artifact_hash,
            "commit": job.commit_hash,
            "use": job.use_kind.as_str(),
            "toolchain": built.toolchain,
            "flags": built.flags,
        });
        if let (Some(obj), Some(ref exp)) = (built_ev.as_object_mut(), &built.expected_path) {
            obj.insert("expected_path".to_string(), serde_json::json!(exp));
        }
        self.ledger.append("artifact.built", "bench", built_ev)?;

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

        self.ledger.append(
            "artifact.checked",
            "bench",
            serde_json::json!({
                "hash": artifact_hash,
                "exact": check_result.exact,
                "checks": check_result.details,
            }),
        )?;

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
        self.ensure_series_and_job_in_ledger(job_id, Some(artifact_hash))?;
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
        let (arms, run_order) = {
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
            (job.arms.clone(), job.run_order.clone())
        };
        if self.ledger_has_job(job_id)? {
            let mut ev = serde_json::json!({
                "id": job_id,
                "state": next.as_str(),
            });
            if let Some(obj) = ev.as_object_mut() {
                if let Some(ref a) = arms {
                    obj.insert("arms".to_string(), arms_to_ledger_json(a));
                }
                if let Some(ref o) = run_order {
                    obj.insert("order".to_string(), serde_json::json!(o));
                }
            }
            self.ledger.append("job.changed", "bench", ev)?;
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
        self.record_refused_job_in_ledger(job_id)?;
        self.persist()?;
        Ok(())
    }

    fn apply_collected_result(
        &mut self,
        job_id: &str,
        collected: EvalCollectResult,
        eval_agent: &EvalAgent,
    ) -> Result<()> {
        let collected_trials = collected.trials.clone();
        let raw_bytes = serde_json::to_vec(&collected)?;
        let raw_blob_hash = self.ledger.store_blob(&raw_bytes)?;

        // Store every raw trial (D10), avoiding duplicates on repeated collect.
        let existing_keys: BTreeSet<(String, u32)> = self
            .state
            .trials
            .iter()
            .map(|t| (t.job.clone(), t.index))
            .collect();
        for trial in &collected_trials {
            if !existing_keys.contains(&(trial.job.clone(), trial.index)) {
                self.state.trials.push(trial.clone());
            }
        }

        // Persist raw trials to Ledger (append-only truth).
        if self.ledger_has_job(job_id)? {
            for trial in &collected_trials {
                if !self.ledger_has_trial(&trial.job, trial.index)? {
                    let telemetry_blob = match &trial.telemetry {
                        Some(tel) => Some(self.ledger.store_blob(&serde_json::to_vec(tel)?)?),
                        None => None,
                    };
                    let t_id = self.ledger.next_id("t")?;
                    let mut t_ev = serde_json::json!({
                        "id": t_id,
                        "job": trial.job,
                        "index": trial.index as i64,
                        "arm": trial.arm,
                        "role": trial.role.as_str(),
                        "artifact": trial.artifact,
                        "lead_in": trial.lead_in,
                        "interrupted": trial.interrupted,
                        "score": trial.score,
                        "process_age_s": trial.process_age_s,
                        "setup_s": trial.setup_s,
                        "path": trial.path,
                        "started_at": trial.started_at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
                    });
                    if let Some(obj) = t_ev.as_object_mut() {
                        if let Some(temp) = trial.start_temp_c {
                            obj.insert("start_temp_c".to_string(), serde_json::json!(temp));
                        }
                        if let Some(sec) = trial.seconds {
                            obj.insert("seconds".to_string(), serde_json::json!(sec));
                        }
                        if let Some(ref c) = trial.counters {
                            obj.insert("counters".to_string(), c.clone());
                        }
                        if let Some(ref tb) = telemetry_blob {
                            obj.insert("telemetry".to_string(), serde_json::json!(tb));
                        }
                    }
                    self.ledger.append("trial.recorded", "bench", t_ev)?;
                }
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
            final_state,
            final_void_reason,
            final_wait_s,
            final_held_s,
            final_foreign,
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
                job.state,
                job.void_reason,
                job.wait_s,
                job.held_s,
                job.foreign_seen.clone(),
            )
        };

        if self.ledger_has_job(job_id)? {
            let mut j_ev = serde_json::json!({
                "id": job_id,
                "state": final_state.as_str(),
                "wait_s": final_wait_s,
                "held_s": final_held_s,
                "foreign": final_foreign,
                "raw": raw_blob_hash,
            });
            if let (Some(obj), Some(vr)) = (j_ev.as_object_mut(), final_void_reason) {
                obj.insert("reason".to_string(), serde_json::json!(vr.as_str()));
            }
            self.ledger.append("job.changed", "bench", j_ev)?;
        }

        // Check D21 null freeze whenever a job finishes cleanly.
        if final_state == JobState::Done {
            self.update_null_freeze_state(&evaluator_id)?;
        }

        // Handle consecutive void counter and automatic replacement (04-measuring-service.md §6.4).
        let is_void = final_state == JobState::Void;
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
                let replacement_id = self.ledger.next_id("j")?;
                self.state.next_job_seq = self.state.next_job_seq.saturating_add(1);
                let now = Utc::now();
                let arms = self.state.jobs[job_id].arms.clone();
                let run_order = self.state.jobs[job_id].run_order.clone();
                let replacement = JobRecord {
                    id: replacement_id.clone(),
                    series: series_id.clone(),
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
                self.state.jobs.insert(replacement_id.clone(), replacement);
                let art_opt = self.state.series[&series_id].artifact.clone();
                self.ensure_series_and_job_in_ledger(&replacement_id, art_opt.as_deref())?;
            }
        } else if let Some(s) = self.state.series.get_mut(&series_id) {
            s.consecutive_voids = 0;
        }

        // Forget job files on evaluator once safely persisted in bench state.
        self.persist()?;
        let _ = eval_agent.forget(job_id);
        Ok(())
    }

    fn ledger_has_series(&self, series_id: &str) -> Result<bool> {
        Ok(self.ledger.has_series(series_id)?)
    }

    fn ledger_has_job(&self, job_id: &str) -> Result<bool> {
        Ok(self.ledger.has_job(job_id)?)
    }

    fn ledger_has_trial(&self, job_id: &str, idx: u32) -> Result<bool> {
        Ok(self.ledger.has_trial(job_id, idx)?)
    }

    fn ensure_series_and_job_in_ledger(
        &mut self,
        job_id: &str,
        artifact_hash: Option<&str>,
    ) -> Result<()> {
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

        let Some(base_id) = self.resolve_base_id(&series.base_commit)? else {
            return Err(BenchError::InvalidJob(format!(
                "missing registered base_id in ledger for base commit '{}'",
                series.base_commit
            )));
        };
        let art = artifact_hash
            .or(series.artifact.as_deref())
            .unwrap_or(&series.base_artifact);

        if !self.ledger_has_series(&series.id)? {
            let mut s_ev = serde_json::json!({
                "id": series.id,
                "use": series.use_kind.as_str(),
                "base": base_id,
                "base_artifact": series.base_artifact,
                "artifact": art,
                "evaluator_id": series.evaluator_id,
                "protocol_version": series.protocol_version as i64,
                "judge_lock": self.core_pack.judge_lock,
            });
            if let Some(obj) = s_ev.as_object_mut() {
                if let Some(ref q) = series.question {
                    obj.insert("question".to_string(), serde_json::json!(q));
                }
                if let Some(ref l) = series.leg {
                    obj.insert("leg".to_string(), serde_json::json!(l));
                }
                if let Some(ref sw) = series.switch {
                    obj.insert("switch".to_string(), serde_json::json!(sw));
                }
                if let Some(ref rem) = series.removes {
                    obj.insert("removes".to_string(), serde_json::json!(rem));
                }
                if let Some(ref bs) = series.blind_spot {
                    obj.insert("blind_spot".to_string(), serde_json::json!(bs));
                }
            }
            self.ledger.append("series.opened", "bench", s_ev)?;
        }

        if !self.ledger_has_job(&job.id)? {
            let mut j_ev = serde_json::json!({
                "id": job.id,
                "series": job.series,
                "state": job.state.as_str(),
                "priority": job.priority as i64,
                "commit": job.commit_hash,
            });
            if let Some(obj) = j_ev.as_object_mut() {
                if let Some(ref a) = job.arms {
                    obj.insert("arms".to_string(), arms_to_ledger_json(a));
                }
                if let Some(ref o) = job.run_order {
                    obj.insert("order".to_string(), serde_json::json!(o));
                }
                if let Some(r) = job.refusal {
                    obj.insert("reason".to_string(), serde_json::json!(r.as_str()));
                }
                if let Some(ref d) = job.detail {
                    obj.insert("detail".to_string(), serde_json::json!(d));
                }
            }
            self.ledger.append("job.created", "bench", j_ev)?;
        }
        Ok(())
    }

    fn record_refused_job_in_ledger(&mut self, job_id: &str) -> Result<()> {
        let Some(job) = self.state.jobs.get(job_id).cloned() else {
            return Ok(());
        };
        // MarkedCeiling cannot open a `candidate` series against a never_exact artifact by epistemic rule;
        // the `artifact` table already carries `never_exact = 1`.
        if job.refusal == Some(RefusalReason::MarkedCeiling) {
            return Ok(());
        }
        let series_art = self
            .state
            .series
            .get(&job.series)
            .and_then(|s| s.artifact.clone());
        if self.ledger_has_job(job_id)? {
            let mut j_ev = serde_json::json!({
                "id": job.id,
                "state": "refused",
            });
            if let Some(obj) = j_ev.as_object_mut() {
                if let Some(r) = job.refusal {
                    obj.insert("reason".to_string(), serde_json::json!(r.as_str()));
                }
                if let Some(ref d) = job.detail {
                    obj.insert("detail".to_string(), serde_json::json!(d));
                }
            }
            self.ledger.append("job.changed", "bench", j_ev)?;
        } else {
            self.ensure_series_and_job_in_ledger(job_id, series_art.as_deref())?;
        }
        Ok(())
    }

    /// Checks D21 null freeze state immediately and returns whether acceptances are frozen.
    pub fn check_null_freeze_now(&mut self, evaluator_id: &str) -> Result<bool> {
        self.update_null_freeze_state(evaluator_id)?;
        let frozen = self
            .ledger
            .get_state(&format!("freeze:{evaluator_id}"))?
            .and_then(|v| v.get("frozen").and_then(|b| b.as_bool()))
            .unwrap_or(false);
        Ok(frozen)
    }

    /// Best-effort cancel of any running evaluator jobs during `hx stop` (`01-architecture.md` §9).
    /// Preserves already-finished jobs cleanly, returns interrupted jobs from `Running -> Ready`
    /// keeping `created_at` without voiding or incrementing `consecutive_voids`, and never blocks
    /// if the evaluator is unreachable.
    pub fn cancel_running_jobs_for_stop(&mut self, eval_agent: &EvalAgent) -> Result<Vec<String>> {
        let running_ids: Vec<String> = self
            .state
            .jobs
            .values()
            .filter(|j| j.state == JobState::Running)
            .map(|j| j.id.clone())
            .collect();
        let mut cancelled = Vec::new();
        for job_id in running_ids {
            // If the job already finished on the evaluator before stop, collect and preserve it.
            if let Ok(st) = eval_agent.status(&job_id) {
                if st.status == EvalJobStatus::Finished {
                    if let Ok(collected) = eval_agent.collect(&job_id) {
                        let _ = self.apply_collected_result(&job_id, collected, eval_agent);
                        continue;
                    }
                }
            }

            let _ = eval_agent.cancel(&job_id);
            let _ = eval_agent.forget(&job_id);

            // Mark any prior partial trials for this job id interrupted so they never enter verdicts,
            // and transition Running -> Ready preserving `created_at` without voiding the job.
            for t in &mut self.state.trials {
                if t.job == job_id {
                    t.interrupted = true;
                }
            }
            if let Some(job) = self.state.jobs.get_mut(&job_id) {
                job.state = JobState::Ready;
                job.started_at = None;
                job.ended_at = None;
            }
            if self.ledger_has_job(&job_id)? {
                let _ = self.ledger.append(
                    "job.changed",
                    "bench",
                    serde_json::json!({
                        "id": job_id,
                        "state": "ready",
                        "reason": "owner_stop",
                    }),
                );
            }
            cancelled.push(job_id);
        }
        self.persist()?;
        Ok(cancelled)
    }

    fn update_null_freeze_state(&mut self, evaluator_id: &str) -> Result<()> {
        let proto = self.pack.protocol.version as i64;
        let null_diffs = self.oriented_null_history(evaluator_id, proto)?;
        let freeze = hx_judge::check_null_freeze(&null_diffs, self.pack.verdict.planned_job_error);
        let prev_frozen = self
            .ledger
            .get_state(&format!("freeze:{evaluator_id}"))?
            .and_then(|v| v.get("frozen").and_then(|b| b.as_bool()))
            .unwrap_or(false);

        if freeze.frozen != prev_frozen {
            let reason = if freeze.frozen {
                freeze
                    .reason
                    .map(|r| r.as_str())
                    .unwrap_or("spread")
                    .to_string()
            } else {
                "recovered".to_string()
            };
            let mut ev = serde_json::json!({
                "frozen": freeze.frozen,
                "evaluator_id": evaluator_id,
                "reason": reason,
            });
            if let Some(obj) = ev.as_object_mut() {
                if let Some(m) = freeze.null_mean {
                    obj.insert("null_mean".to_string(), serde_json::json!(m));
                }
                if let Some(se) = freeze.null_se {
                    obj.insert("null_se".to_string(), serde_json::json!(se));
                }
                if let Some(sd) = freeze.null_spread {
                    obj.insert("null_spread".to_string(), serde_json::json!(sd));
                }
            }
            self.ledger.append("freeze.changed", "bench", ev)?;
        }
        Ok(())
    }

    /// Queue a follow-up job in an existing series whose artifact is already pinned (e.g. jobs 2..8).
    pub fn queue_followup_job(&mut self, series_id: &str, priority: u8) -> Result<JobRecord> {
        let first_job = self
            .state
            .jobs
            .values()
            .find(|j| j.series == series_id && j.arms.is_some() && j.run_order.is_some())
            .cloned()
            .ok_or_else(|| {
                BenchError::InvalidJob(format!(
                    "series '{series_id}' has no pinned job to follow up"
                ))
            })?;
        let job_id = self.ledger.next_id("j")?;
        self.state.next_job_seq = self.state.next_job_seq.saturating_add(1);
        let now = Utc::now();
        let job = JobRecord {
            id: job_id.clone(),
            series: series_id.to_string(),
            state: JobState::Ready,
            priority,
            commit_hash: first_job.commit_hash,
            base_commit: first_job.base_commit,
            use_kind: first_job.use_kind,
            arms: first_job.arms,
            run_order: first_job.run_order,
            evaluator_id: first_job.evaluator_id,
            protocol_version: first_job.protocol_version,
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
            device_file: first_job.device_file,
            foreign_pid_file: first_job.foreign_pid_file,
            poll_interval_ms: first_job.poll_interval_ms,
        };
        self.state.jobs.insert(job_id.clone(), job.clone());
        let art_opt = self.state.series[series_id].artifact.clone();
        self.ensure_series_and_job_in_ledger(&job_id, art_opt.as_deref())?;
        self.persist()?;
        Ok(job)
    }

    /// Evaluate a series through `hx_judge::judge` at the current look, recording `verdict.recorded`
    /// with D57 `judge_lock` and `origin: "measured"` if a look is due.
    pub fn evaluate_series_look(&mut self, series_id: &str) -> Result<Option<EvaluatedVerdict>> {
        let series = self
            .state
            .series
            .get(series_id)
            .cloned()
            .ok_or_else(|| BenchError::InvalidJob(format!("missing series '{series_id}'")))?;

        // While acceptances are frozen on this evaluator, no look is computed (04-measuring-service.md §8.10).
        let is_frozen = self
            .ledger
            .get_state(&format!("freeze:{}", series.evaluator_id))?
            .and_then(|v| v.get("frozen").and_then(|b| b.as_bool()))
            .unwrap_or(false);
        if is_frozen {
            return Ok(None);
        }

        let null_diffs =
            self.oriented_null_history(&series.evaluator_id, series.protocol_version as i64)?;
        let plan = hx_judge::VerdictPlan::from_null_history(
            &null_diffs,
            self.pack.verdict.planned_job_error,
            self.pack.verdict.smallest_gain,
            series.blind_spot.clone(),
        );
        let trials = self.orient_trials(self.ledger.trials_for_series(series_id)?);
        let verdict = hx_judge::judge(&trials, &plan);

        let (Some(mean), Some(se)) = (verdict.mean, verdict.se) else {
            return Ok(None);
        };

        let v_id = self.ledger.next_id("v")?;
        let judge_lock = self.core_pack.judge_lock.clone();
        self.ledger.append(
            "verdict.recorded",
            "bench",
            serde_json::json!({
                "id": v_id,
                "series": series_id,
                "outcome": verdict.outcome.as_str(),
                "mean": mean,
                "se": se,
                "jobs": verdict.jobs,
                "plan": verdict.plan,
                "protocol_version": series.protocol_version as i64,
                "judge_lock": judge_lock,
                "origin": "measured",
            }),
        )?;

        Ok(Some(EvaluatedVerdict {
            id: v_id,
            series_id: series_id.to_string(),
            judge_lock,
            verdict,
        }))
    }

    /// Run a measurement request end-to-end (build -> check -> jobs -> judge/price/trace)
    /// against `eval_agent`, recording all events and verdicts in `Ledger`.
    pub fn measure_to_verdict(
        &mut self,
        req: MeasureRequest,
        eval_agent: &EvalAgent,
    ) -> Result<MeasureSeriesResult> {
        let use_kind = req.use_kind;
        let removes = req.removes.clone();
        let evaluator_id = req.evaluator_id.clone();

        let job1 = self.submit_measure(req)?;
        if job1.state == JobState::Refused {
            return Ok(MeasureSeriesResult::Refused {
                job_id: job1.id,
                series_id: job1.series,
                reason: job1.refusal.unwrap_or(RefusalReason::Path),
                detail: job1.detail.unwrap_or_default(),
            });
        }

        let after_check = self.build_and_check_job(&job1.id, eval_agent)?;
        if after_check.state == JobState::Refused {
            return Ok(MeasureSeriesResult::Refused {
                job_id: after_check.id,
                series_id: after_check.series,
                reason: after_check.refusal.unwrap_or(RefusalReason::Exactness),
                detail: after_check.detail.unwrap_or_default(),
            });
        }

        let series_id = after_check.series.clone();
        let artifact = self.state.series[&series_id]
            .artifact
            .clone()
            .unwrap_or_default();

        match use_kind {
            BuildUse::Trace => {
                let done = self.run_ready_job_sync(&after_check.id, eval_agent)?;
                if done.state == JobState::Void {
                    return Ok(MeasureSeriesResult::Voided {
                        series_id,
                        reason: done
                            .void_reason
                            .map(|r| r.as_str().to_string())
                            .unwrap_or_else(|| "void".to_string()),
                    });
                }
                let trial_count = self.trials_for_job(&done.id).len();
                Ok(MeasureSeriesResult::Trace {
                    series_id,
                    job_id: done.id,
                    artifact,
                    trial_count,
                })
            }
            BuildUse::Ceiling => {
                // Ceiling runs 2 jobs and records a measured `price` claim (04-measuring-service.md §10.1).
                let done_jobs = self.run_series_to_done_count(&series_id, 2, 4, eval_agent)?;
                if done_jobs.len() < 2 {
                    return Ok(MeasureSeriesResult::Voided {
                        series_id,
                        reason: "consecutive_voids".to_string(),
                    });
                }
                let trials = self.orient_trials(self.ledger.trials_for_series(&series_id)?);
                let (summaries, _) = hx_judge::summarize_jobs(&trials);
                let diffs: Vec<f64> = summaries.iter().map(|s| s.d).collect();
                let mean = hx_judge::exact_mean(&diffs).unwrap_or(0.0);
                let proto = self.pack.protocol.version as i64;
                let null_diffs = self.oriented_null_history(&evaluator_id, proto)?;
                let est =
                    hx_judge::compute_job_error(&null_diffs, self.pack.verdict.planned_job_error);
                let se = est.job_error / (diffs.len().max(1) as f64).sqrt();

                let removed_name = removes.unwrap_or_else(|| "unspecified".to_string());
                let base_commit = self.state.series[&series_id].base_commit.clone();
                let base_id = self.resolve_base_id(&base_commit)?;
                let claim_id = self.ledger.next_id("c")?;
                let mut claim_ev = serde_json::json!({
                    "id": claim_id,
                    "kind": "price",
                    "statement": format!("Removing {removed_name} changes score by {mean:+.4} (se {se:.4})"),
                    "origin": "measured",
                    "evidence": [series_id],
                    "class": "private",
                    "scope": format!("removing {removed_name}, by this ceiling arm"),
                    "removed": removed_name,
                    "value": mean,
                    "se": se,
                    "jobs": diffs.len() as i64,
                });
                if let (Some(obj), Some(b_id)) = (claim_ev.as_object_mut(), base_id) {
                    obj.insert("base".to_string(), serde_json::json!(b_id));
                }
                self.ledger.append("claim.added", "bench", claim_ev)?;

                Ok(MeasureSeriesResult::Ceiling {
                    series_id,
                    artifact,
                    claim_id,
                    mean,
                    se,
                    jobs: done_jobs,
                    spread_provisional: est.spread_provisional,
                })
            }
            _ => {
                // Candidate / Panel / Stack / Base: run looks [2, 4, 8] until terminal outcome.
                // Stop immediately if acceptances are frozen instead of wasting 8 jobs.
                if self.check_null_freeze_now(&evaluator_id)? {
                    return Err(BenchError::Refused(format!(
                        "acceptances are frozen on evaluator '{evaluator_id}'"
                    )));
                }
                let mut looks = Vec::new();
                for target_jobs in [2usize, 4usize, 8usize] {
                    let priority = if target_jobs == 2 { 5 } else { 2 };
                    let done_jobs = self.run_series_to_done_count(
                        &series_id,
                        target_jobs,
                        priority,
                        eval_agent,
                    )?;
                    if done_jobs.len() < target_jobs {
                        return Ok(MeasureSeriesResult::Voided {
                            series_id,
                            reason: "consecutive_voids".to_string(),
                        });
                    }
                    if let Some(ev) = self.evaluate_series_look(&series_id)? {
                        let is_term = ev.verdict.outcome.is_terminal();
                        looks.push(ev.clone());
                        if is_term {
                            return Ok(MeasureSeriesResult::Candidate {
                                series_id,
                                artifact,
                                looks,
                                final_verdict: Box::new(ev),
                            });
                        }
                    } else if self.check_null_freeze_now(&evaluator_id)? {
                        return Err(BenchError::Refused(format!(
                            "acceptances became frozen on evaluator '{evaluator_id}' during series '{series_id}'"
                        )));
                    }
                }
                let final_verdict = looks.last().cloned().ok_or_else(|| {
                    BenchError::InvalidJob(format!(
                        "series '{series_id}' completed without producing a verdict (frozen?)"
                    ))
                })?;
                Ok(MeasureSeriesResult::Candidate {
                    series_id,
                    artifact,
                    looks,
                    final_verdict: Box::new(final_verdict),
                })
            }
        }
    }

    /// Run jobs in `series_id` until `target_done` jobs are `Done` (or consecutive voids stop replacement).
    pub fn run_series_to_done_count(
        &mut self,
        series_id: &str,
        target_done: usize,
        priority: u8,
        eval_agent: &EvalAgent,
    ) -> Result<Vec<String>> {
        if !self.state.series.contains_key(series_id) {
            return Err(BenchError::InvalidJob(format!(
                "missing series '{series_id}'"
            )));
        }
        loop {
            let done_ids: Vec<String> = self
                .state
                .jobs
                .values()
                .filter(|j| j.series == series_id && j.state == JobState::Done)
                .map(|j| j.id.clone())
                .collect();
            if done_ids.len() >= target_done {
                return Ok(done_ids);
            }

            let ready_id = self
                .state
                .jobs
                .values()
                .find(|j| j.series == series_id && j.state == JobState::Ready)
                .map(|j| j.id.clone());

            let next_id = match ready_id {
                Some(id) => id,
                None => {
                    let consecutive_voids = self
                        .state
                        .series
                        .get(series_id)
                        .ok_or_else(|| {
                            BenchError::InvalidJob(format!("missing series '{series_id}'"))
                        })?
                        .consecutive_voids;
                    if consecutive_voids >= 2 {
                        return Ok(done_ids);
                    }
                    let j = self.queue_followup_job(series_id, priority)?;
                    j.id
                }
            };

            self.run_ready_job_sync(&next_id, eval_agent)?;
        }
    }

    /// Invoke pack's `./official read` live and record `bar.read` in `Ledger` (never uses a stored bar).
    pub fn read_official(&mut self) -> Result<OfficialReadOutput> {
        let scratch = ScratchDir::new("official-read")?;
        let env = build_step_env(&self.path_var, scratch.path(), &self.pack_dir, None)?;
        let exe = self.pack_dir.join(&self.pack.official.cmd);
        let mut cmd = Command::new(&exe);
        cmd.arg("read")
            .current_dir(scratch.path())
            .env_clear()
            .envs(&env)
            .stdin(Stdio::null());
        let output = run_command_with_timeout(cmd, Some(60))?;
        if !output.status.success() {
            return Err(BenchError::PackContract(format!(
                "official read failed (status {:?}): {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        let parsed: OfficialReadOutput = serde_json::from_slice(&output.stdout).map_err(|e| {
            BenchError::PackContract(format!(
                "invalid official read JSON: {e}; stdout={}",
                String::from_utf8_lossy(&output.stdout)
            ))
        })?;
        if parsed.v != 1 {
            return Err(BenchError::PackContract(format!(
                "unsupported official read version {}",
                parsed.v
            )));
        }

        if !parsed.none {
            if let (Some(bar), Some(step)) = (parsed.bar, parsed.step) {
                let mut ev = serde_json::json!({
                    "bar": bar,
                    "step": step,
                });
                if let (Some(obj), Some(inflight)) = (ev.as_object_mut(), parsed.in_flight) {
                    obj.insert("in_flight".to_string(), serde_json::json!(inflight));
                }
                self.ledger.append("bar.read", "watcher", ev)?;
            }
        }
        Ok(parsed)
    }

    /// Fetch a public tree from `./official read --tree <item_id> <out_dir>`.
    pub fn fetch_official_tree(&self, item_id: &str, out_dir: &Path) -> Result<()> {
        if item_id.is_empty()
            || item_id.starts_with('-')
            || item_id.contains('/')
            || item_id.contains('\\')
            || item_id.contains("..")
            || item_id.contains('\0')
        {
            return Err(BenchError::InvalidJob(format!(
                "invalid official item_id '{item_id}'"
            )));
        }
        let scratch = ScratchDir::new("official-tree")?;
        let env = build_step_env(&self.path_var, scratch.path(), &self.pack_dir, None)?;
        let exe = self.pack_dir.join(&self.pack.official.cmd);
        let mut cmd = Command::new(&exe);
        cmd.arg("read")
            .arg("--tree")
            .arg(item_id)
            .arg(out_dir)
            .current_dir(scratch.path())
            .env_clear()
            .envs(&env)
            .stdin(Stdio::null());
        let output = run_command_with_timeout(cmd, Some(60))?;
        if !output.status.success() {
            return Err(BenchError::PackContract(format!(
                "official read --tree {item_id} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        Ok(())
    }

    /// Compute and persist a lineage calibration record (`calibration.recorded`, M0-09 / M0-T11).
    pub fn calibrate_lineage(
        &mut self,
        lineage: &str,
        evaluator_id: &str,
        trees: &[hx_judge::PanelTreeInput],
        s_official: f64,
        conditions: Option<serde_json::Value>,
    ) -> Result<(String, hx_judge::CalibrationRecord)> {
        let proto = self.pack.protocol.version as i64;
        let null_diffs = self.oriented_null_history(evaluator_id, proto)?;
        let est = hx_judge::compute_job_error(&null_diffs, self.pack.verdict.planned_job_error);
        let rec =
            hx_judge::compute_calibration(lineage, evaluator_id, trees, s_official, est.job_error)?;

        let cal_id = self.ledger.next_id("x")?;
        let tree_ids: Vec<&str> = rec.trees.iter().map(|t| t.tree_id.as_str()).collect();
        let series_ids: Vec<&str> = rec
            .trees
            .iter()
            .filter_map(|t| t.series_id.as_deref())
            .collect();
        let mut ev = serde_json::json!({
            "id": cal_id,
            "lineage": rec.lineage,
            "evaluator_id": rec.evaluator_id,
            "local_mean": rec.local_mean,
            "official_mean": rec.official_mean,
            "offset": rec.offset,
            "error": rec.error,
            "trees": tree_ids,
            "series": series_ids,
        });
        if let (Some(obj), Some(cond)) = (ev.as_object_mut(), conditions) {
            obj.insert("conditions".to_string(), cond);
        }
        self.ledger.append("calibration.recorded", "bench", ev)?;
        Ok((cal_id, rec))
    }

    /// Evaluate `hx chance <tree>` using live `./official read`, stored calibration, and
    /// `hx_judge::evaluate_chance_for_tree` (M0-T05, M0-T11).
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_chance(
        &mut self,
        tree_id: &str,
        lineage: &str,
        evaluator_id: &str,
        predicted_mean: f64,
        s_official: f64,
        s_local: f64,
        bad_draw_rate: f64,
        exclusive_runs: usize,
    ) -> Result<std::result::Result<hx_judge::TreeChanceReport, hx_judge::ChanceRefusal>> {
        let marked_ceiling = self
            .check_not_marked_ceiling(Some(tree_id), Some(tree_id))
            .is_err();

        let (has_official, live_bar) = match self.read_official() {
            Ok(out) => {
                if out.none {
                    (false, None)
                } else {
                    let lb = match (out.bar, out.step) {
                        (Some(bar), Some(step)) => Some(hx_judge::LiveBar { bar, step }),
                        _ => None,
                    };
                    (true, lb)
                }
            }
            Err(_) => (true, None),
        };

        let calibration = self.ledger.latest_calibration(lineage, evaluator_id)?;
        let req = hx_judge::TreeChanceRequest {
            tree_id: tree_id.to_string(),
            lineage: lineage.to_string(),
            marked_ceiling,
            has_official_evaluator: has_official,
            live_bar,
            calibration,
            predicted_mean,
            s_official,
            s_local,
            bad_draw_rate,
            exclusive_runs,
        };
        Ok(hx_judge::evaluate_chance_for_tree(&req))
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

    fn acquire_check_evaluator_lock(
        &self,
        job: &JobRecord,
        eval_agent: &EvalAgent,
    ) -> Result<Option<crate::eval_agent::EvalLockGuard>> {
        if self.pack.check.needs != StepNeeds::Evaluator {
            return Ok(None);
        }
        let probe: Box<dyn DeviceProbe> =
            if job.device_file.is_some() || job.foreign_pid_file.is_some() {
                Box::new(FileDeviceProbe {
                    device_file: job
                        .device_file
                        .clone()
                        .unwrap_or_else(|| eval_agent.root().join("nonexistent-device.json")),
                    foreign_pid_file: job.foreign_pid_file.clone(),
                })
            } else {
                Box::new(PackDeviceProbe {
                    pack_dir: self.pack_dir.clone(),
                    run_cmd: self.pack.run.cmd.clone(),
                    path_var: self.path_var.clone(),
                })
            };
        let poll_interval = Duration::from_millis(job.poll_interval_ms.max(5));
        loop {
            let report = eval_agent.device(Some(probe.as_ref()))?;
            if report.state == DeviceState::Busy {
                std::thread::sleep(poll_interval);
                continue;
            }
            let guard = eval_agent.acquire_lock()?;
            let report_after = eval_agent.device(Some(probe.as_ref()))?;
            if report_after.state == DeviceState::Busy {
                drop(guard);
                std::thread::sleep(poll_interval);
                continue;
            }
            return Ok(Some(guard));
        }
    }

    fn run_correctness_gate(
        &self,
        job: &JobRecord,
        series: &SeriesRecord,
        artifact_hash: &str,
        eval_agent: &EvalAgent,
    ) -> Result<CheckGateOutcome> {
        let expected_path = self
            .state
            .artifacts
            .get(artifact_hash)
            .and_then(|a| a.expected_path.clone());
        let pinned_dir = self.artifact_dir(artifact_hash);

        // Hold evaluator lock ONLY around check invocations when `check.needs == Evaluator`,
        // honoring foreign-process wait and never holding the lock across `build --off`.
        let full = {
            let _lock_guard = self.acquire_check_evaluator_lock(job, eval_agent)?;
            self.invoke_check(&pinned_dir, None, None)?
        };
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

        // If candidate sits behind a switch, build `--off <switch>` UNLOCKED, then check `--equals <base>`.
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
                    let eq = {
                        let _lock_guard = self.acquire_check_evaluator_lock(job, eval_agent)?;
                        self.invoke_check(&self.artifact_dir(&off_hash), None, Some(&base_dir))?
                    };
                    switch_off_ok = Some(eq.exact);
                    if !eq.exact {
                        exact = false;
                        summary = format!("build --off {sw} does not equal base");
                    }
                }

                if exact && series.force_check {
                    let forced = {
                        let _lock_guard = self.acquire_check_evaluator_lock(job, eval_agent)?;
                        self.invoke_check(&pinned_dir, Some(sw), None)?
                    };
                    let path_matches = match (&expected_path, &forced.path) {
                        (Some(exp), Some(actual)) => actual == exp,
                        (Some(_), None) => false,
                        (None, _) => true,
                    };
                    forced_on_ok = Some(forced.exact && path_matches);
                    if !forced.exact {
                        exact = false;
                        summary = format!("check --force {sw} failed");
                    } else if !path_matches {
                        exact = false;
                        summary = format!(
                            "check --force {sw} took path {:?}, expected {:?}",
                            forced.path, expected_path
                        );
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

fn arms_to_ledger_json(arms: &[ArmSpec]) -> serde_json::Value {
    serde_json::Value::Array(
        arms.iter()
            .map(|a| {
                serde_json::json!({
                    "name": a.name,
                    "role": a.role.as_str(),
                    "artifact": a.artifact,
                })
            })
            .collect(),
    )
}

fn verify_git_commit(repo_dir: &Path, commit: &str) -> Result<String> {
    if commit.is_empty() || commit.starts_with('-') || commit.contains('\0') {
        return Err(BenchError::Git(format!(
            "invalid commit reference '{commit}'"
        )));
    }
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
    let sha = String::from_utf8_lossy(&out.stdout)
        .trim()
        .to_ascii_lowercase();
    if !is_valid_git_sha40(&sha) {
        return Err(BenchError::Git(format!(
            "git rev-parse returned non-canonical SHA '{sha}' for '{commit}'"
        )));
    }
    Ok(sha)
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
