//! Measuring service (`bench`): clean-tree git builds, editable-path enforcement,
//! artifact pinning, correctness gate, permanent `never_exact` ceiling marks,
//! priority queue with ageing, job state machine, and crash reconciliation by job id.

use crate::common::{
    atomic_write_json, build_d20_order, build_step_env, compute_artifact_hash, copy_dir_writable,
    default_safe_path, files_under, is_same_file, is_valid_git_sha40, matches_editable_patterns,
    remove_tree_force, set_tree_readonly, truncate_str_chars, ArmRole, ArmSpec, BenchError,
    BuildUse, ForeignSighting, GateReason, JobState, PackConfig, RefusalReason, Result,
    ScoreDirection, ScratchDir, StepNeeds, TrialRecord, VoidReason,
};
use crate::eval_agent::{
    DeviceProbe, DeviceState, EvalAgent, EvalCollectResult, EvalJobSpec, EvalJobStatus,
    FileDeviceProbe, PackDeviceProbe,
};
use crate::judge_suite::{JudgeSuiteReport, SUITE_TESTS};
use crate::program_suite::changed_file;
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
    /// Goal of this series, fixed when it is created.
    #[serde(default)]
    pub goal: Option<String>,
    /// The locked judge of that goal. Without a goal the pack's own hash is the lock.
    #[serde(default)]
    pub judge: Option<SeriesJudge>,
    /// Made by [`BenchService::submit_ungated`]: never timed.
    #[serde(default)]
    pub ungated: bool,
    /// Why the series ended without a verdict: `reason: detail`. Nothing more is run for it.
    #[serde(default)]
    pub ended: Option<String>,
}

/// What a series takes from the locked judge of its goal, fixed when the series is created.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesJudge {
    pub id: String,
    pub lock_hash: String,
    /// Working gates, beside the pack's own `check`.
    #[serde(default)]
    pub gates: Vec<JudgeStage>,
    #[serde(default)]
    pub wires: Vec<JudgeWire>,
    /// Whether the gates and the wires ran on the pinned artifact of this series.
    #[serde(default)]
    pub ran: bool,
}

/// One stage of a judge that is a program of the pack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JudgeStage {
    pub id: String,
    pub cmd: String,
    /// Whether it uses the evaluator, so that it waits for it as a run does.
    #[serde(default)]
    pub on_evaluator: bool,
}

impl SeriesJudge {
    pub(crate) fn needs_evaluator(&self) -> bool {
        let wires = self.wires.iter().map(|w| &w.stage);
        self.gates.iter().chain(wires).any(|s| s.on_evaluator)
    }
}

impl JudgeStage {
    pub(crate) fn of(stage: &hx_core::PlanStage) -> Option<Self> {
        Some(Self {
            id: stage.id.clone(),
            cmd: stage.cmd.clone()?,
            on_evaluator: stage.needs == "evaluator",
        })
    }
}

/// One tripwire, with the level that the suite measured on the starting tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JudgeWire {
    pub id: String,
    pub stage: JudgeStage,
    pub reference: f64,
    pub max_loss: f64,
    /// The level of this series' artifact.
    #[serde(default)]
    pub observed: Option<f64>,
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
    /// Goal of the requests that name no question ([`BenchService::set_goal`]).
    goal: Option<String>,
    /// The draft judge of the suite's own bench, which has no goal ([`crate::program_suite`]).
    pub(crate) draft_judge: Option<SeriesJudge>,
    /// Whether a check that needs a busy evaluator waits for it. The supervisor's loop does not: it
    /// has other work, and the job stays queued.
    pub(crate) waits_for_evaluator: bool,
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
        // What a killed bench left half built.
        let _ = remove_tree_force(&home_dir.join("build"));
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

        let mut waiting = BTreeSet::new();
        let series = &state.series;
        for job in state.jobs.values_mut().filter(|j| !j.state.is_terminal()) {
            // A check that was cut off: left as it is, it would be timed without a judge.
            if series.get(&job.series).is_some_and(|s| s.ungated) {
                job.state = JobState::Void;
                job.detail = Some("the bench stopped during a check".to_string());
            } else {
                waiting.insert(job.series.clone());
            }
        }

        let mut bench = Self {
            home_dir,
            pack_dir,
            core_pack,
            pack,
            ledger,
            repo_dir,
            path_var: default_safe_path(),
            state,
            goal: None,
            draft_judge: None,
            waits_for_evaluator: true,
        };
        // What the owner changed while the bench was closed ends the series that it concerns.
        for series in waiting {
            bench.end_if_it_may_not_go_on(&series, false)?;
        }
        Ok(bench)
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
    pub(crate) fn orient_trials(
        &self,
        mut trials: Vec<hx_judge::TrialInput>,
    ) -> Vec<hx_judge::TrialInput> {
        if self.pack.pack.score_direction == ScoreDirection::Lower {
            for t in &mut trials {
                t.score = self.pack.pack.score_direction.orient_score(t.score);
            }
        }
        trials
    }

    /// Orient null history diffs according to `pack.score_direction`.
    fn oriented_null_history(&self, evaluator_id: &str, proto: i64) -> Result<Vec<f64>> {
        Ok(self.orient_null_diffs(self.ledger.null_history(evaluator_id, proto)?))
    }

    /// The null history that counts for a series: under a judge, only that judge's own (D57).
    fn null_history_of_series(&self, series: &SeriesRecord) -> Result<Vec<f64>> {
        let proto = series.protocol_version as i64;
        let Some(ref judge) = series.judge else {
            return self.oriented_null_history(&series.evaluator_id, proto);
        };
        Ok(self.orient_null_diffs(self.ledger.null_history_under_lock(
            &series.evaluator_id,
            proto,
            &judge.lock_hash,
        )?))
    }

    pub(crate) fn orient_null_diffs(&self, mut diffs: Vec<f64>) -> Vec<f64> {
        if self.pack.pack.score_direction == ScoreDirection::Lower {
            for d in &mut diffs {
                *d = -*d;
            }
        }
        diffs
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

    /// Names the goal of the following requests that carry no question; `None` clears it. A request
    /// with a question belongs to the goal of that question, whatever is set here.
    pub fn set_goal(&mut self, goal: Option<String>) {
        self.goal = goal;
    }

    /// The goal named by [`BenchService::set_goal`].
    pub fn goal(&self) -> Option<&str> {
        self.goal.as_deref()
    }

    /// Submit a request that gives no verdict (a leg's `./ask check`): it needs no locked judge.
    pub fn submit_ungated(&mut self, req: MeasureRequest) -> Result<JobRecord> {
        self.submit(req, false)
    }

    /// The goal of a request and the judge that decides about it, or why nothing is measured
    /// (`11-goals-and-judges.md` §3, §6.1, §13.4). In a ledger without any goal: neither.
    fn resolve_judge(
        &self,
        question: Option<&str>,
    ) -> Result<(Option<String>, OrRefusal<Option<SeriesJudge>>)> {
        let no_charter = |detail: String| (None, Err((RefusalReason::NoCharter, detail)));
        let work = match (question, &self.goal) {
            (None, Some(goal)) => hx_core::WorkGoal::One(goal.clone()),
            _ => hx_core::goal_for_work(&self.ledger, question)?,
        };
        let goal = match work {
            hx_core::WorkGoal::One(goal) => goal,
            hx_core::WorkGoal::None if !hx_core::has_goals(&self.ledger)? => {
                return Ok((None, Ok(None)));
            }
            hx_core::WorkGoal::None => {
                return Ok(no_charter(match question {
                    Some(q) => {
                        format!("question '{q}' belongs to no goal; nothing is measured for it")
                    }
                    None => "no goal is named for this work; name one with --goal".to_string(),
                }));
            }
            hx_core::WorkGoal::Several(goals) => {
                return Ok(no_charter(format!(
                    "no goal is named for this work; name one with --goal: {}",
                    goals.join(", ")
                )));
            }
        };
        let state: Option<String> = self.ledger.goal_state(&goal)?;
        let judge = match state.as_deref() {
            None => return Ok(no_charter(format!("goal '{goal}' is not in the ledger"))),
            Some("draft" | "active") => self.locked_judge(&goal)?,
            Some(ended) => Err(goal_closed(&goal, ended)),
        };
        Ok((Some(goal), judge.map(Some)))
    }

    /// Why a request of the goal named by [`BenchService::set_goal`] would be refused whatever it
    /// measures. Asked before its base is built, because building a base records it.
    pub fn refusal_before_the_base(
        &self,
        base: Option<&str>,
    ) -> Result<Option<(RefusalReason, String)>> {
        match (self.resolve_judge(None)?.1, base) {
            (Err(refusal), _) => Ok(Some(refusal)),
            (Ok(Some(_)), Some(base)) => self.base_is_not_the_tested_tree(base),
            (Ok(_), _) => Ok(None),
        }
    }

    /// Outside `editable` a base must hold what the pack's source tree holds: the judge was tested
    /// on that tree, and a later entry is only compared with its base
    /// (`11-goals-and-judges.md` §6.1).
    fn base_is_not_the_tested_tree(&self, base: &str) -> Result<Option<Refusal>> {
        let scratch = ScratchDir::new("base")?;
        let tree = scratch.path().join("tree");
        fs::create_dir_all(&tree)?;
        export_clean_git_tree(&self.repo_dir, base, &tree, scratch.path())?;
        let source = &self.core_pack.source_dir;
        let mut paths = files_under(&tree)?;
        paths.extend(files_under(source)?);
        paths.retain(|p| !matches_editable_patterns(p, &self.pack.editable));
        let other: Vec<String> = paths
            .into_iter()
            .filter(|p| !is_same_file(&tree.join(p), &source.join(p)))
            .take(5)
            .collect();
        Ok((!other.is_empty()).then(|| {
            (
                RefusalReason::Path,
                format!(
                    "the base {} is not the tree that the judge was tested on: {}",
                    truncate_str_chars(base, 12),
                    other.join(", ")
                ),
            )
        }))
    }

    /// Why nothing more is run or decided for a series: its goal has ended, its judge is no longer
    /// in force, or with `with_files` a file of the lock changed. `None`: it goes on.
    fn why_it_may_not_go_on(
        &self,
        series: &SeriesRecord,
        with_files: bool,
    ) -> Result<Option<Refusal>> {
        if self.draft_judge.is_some() || series.ungated {
            return Ok(None);
        }
        let (Some(goal), Some(judge)) = (&series.goal, &series.judge) else {
            let detail = "it was asked for before its goal had a judge; measure it again";
            return Ok(hx_core::has_goals(&self.ledger)?
                .then(|| (RefusalReason::NoCharter, detail.to_string())));
        };
        let state = self.ledger.goal_state(goal)?;
        if let Some(ended) = state.filter(|s| s != "draft" && s != "active") {
            return Ok(Some(goal_closed(goal, &ended)));
        }
        let id = &judge.id;
        match self.ledger.locked_judge_of(goal)? {
            Some((now, ..)) if now == *id => {}
            Some((now, ..)) => {
                let detail = format!("judge {id} was replaced by {now}");
                return Ok(Some((RefusalReason::NoJudge, detail)));
            }
            None => {
                let detail = format!("judge {id} is no longer locked");
                return Ok(Some((RefusalReason::NoJudge, detail)));
            }
        }
        if !with_files {
            return Ok(None);
        }
        let Some(lock) = hx_core::JudgeLock::load(&self.ledger, &judge.lock_hash) else {
            return Ok(Some((RefusalReason::NoJudge, OLD_LOCK.to_string())));
        };
        self.changed_since_the_lock(goal, &lock)
    }

    fn changed_since_the_lock(
        &self,
        goal: &str,
        lock: &hx_core::JudgeLock,
    ) -> Result<Option<Refusal>> {
        let plan = self.ledger.read_blob(&lock.plan).ok();
        let plan =
            plan.and_then(|b| hx_core::MeasurementPlan::parse(&String::from_utf8_lossy(&b)).ok());
        let changed = changed_file(&self.core_pack, plan.as_ref(), &lock.files);
        Ok(changed.map(|path| {
            (
                RefusalReason::LockMismatch,
                format!(
                    "'{path}' is not what it was when the judge of {goal} was locked; restore it, or record a new plan, test and lock it"
                ),
            )
        }))
    }

    /// Ends a series that may not go on: its waiting jobs are not run and it gets no verdict. A job
    /// that runs is left to end.
    fn end_if_it_may_not_go_on(&mut self, series_id: &str, with_files: bool) -> Result<bool> {
        let Some(series) = self.state.series.get(series_id) else {
            return Ok(false);
        };
        // A job that ran when the series ended may have left a next one behind it.
        let (refusal, said) = match &series.ended {
            Some(said) => (None, said.clone()),
            None => match self.why_it_may_not_go_on(series, with_files)? {
                Some((reason, detail)) => (Some(reason), format!("{}: {detail}", reason.as_str())),
                None => return Ok(false),
            },
        };
        let (reason, detail) = said.split_once(": ").unwrap_or(("", &said));
        if let Some(series) = self.state.series.get_mut(series_id) {
            series.ended = Some(said.clone());
        }
        let waiting = |j: &&mut JobRecord| {
            j.series == series_id && !j.state.is_terminal() && j.state != JobState::Running
        };
        let mut ended = Vec::new();
        for job in self.state.jobs.values_mut().filter(waiting) {
            job.ended_at = Some(Utc::now());
            job.detail = Some(detail.to_string());
            if job.state == JobState::Ready {
                job.state = JobState::Void;
            } else {
                job.state = JobState::Refused;
                job.refusal = refusal;
            }
            ended.push((job.id.clone(), job.state));
        }
        for (id, state) in ended {
            if state == JobState::Refused {
                self.record_refused_job_in_ledger(&id)?;
            } else if self.ledger_has_job(&id)? {
                let ev = serde_json::json!({
                    "id": id,
                    "state": state.as_str(),
                    "reason": reason,
                    "detail": detail,
                });
                self.ledger.append("job.changed", "bench", ev)?;
            }
        }
        self.persist()?;
        Ok(true)
    }

    /// What `hx measure` says of a series that ended without a verdict.
    fn void_series(&self, series_id: String) -> MeasureSeriesResult {
        let ended = self.state.series[&series_id].ended.clone();
        MeasureSeriesResult::Voided {
            series_id,
            reason: ended.unwrap_or_else(|| "consecutive_voids".to_string()),
        }
    }

    /// The locked judge of `goal`, if it can give a verdict with this pack.
    fn locked_judge(&self, goal: &str) -> Result<OrRefusal<SeriesJudge>> {
        let no_judge = |detail: String| Ok(Err((RefusalReason::NoJudge, detail)));
        let Some((id, kind, lock_hash)) = self.ledger.locked_judge_of(goal)? else {
            return no_judge(format!(
                "goal '{goal}' has no locked judge; no job runs and no verdict is written"
            ));
        };
        if kind != hx_core::JudgeKind::Program.as_str() {
            return no_judge(format!(
                "judge '{id}' is of kind '{kind}'; no command gives verdicts under this kind yet"
            ));
        }

        let read = |hash: &str| self.ledger.read_blob(hash).ok();
        let Some(lock) = hx_core::JudgeLock::load(&self.ledger, &lock_hash) else {
            return no_judge(OLD_LOCK.to_string());
        };
        let report: Option<JudgeSuiteReport> =
            read(&lock.report).and_then(|b| serde_json::from_slice(&b).ok());
        let plan: Option<hx_core::MeasurementPlan> = read(&lock.plan)
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|t| hx_core::MeasurementPlan::parse(&t).ok());
        let (Some(report), Some(plan)) = (report, plan) else {
            return no_judge(OLD_LOCK.to_string());
        };
        if is_old_lock(&self.ledger, &lock_hash) {
            return no_judge(OLD_LOCK.to_string());
        }
        if let Some(refusal) = self.changed_since_the_lock(goal, &lock)? {
            return Ok(Err(refusal));
        }

        let mut judge = SeriesJudge {
            id,
            lock_hash,
            gates: gates_beside_check(&plan, &self.pack.check.cmd),
            wires: Vec::new(),
            ran: false,
        };
        for wire in &plan.tripwire {
            let level = report.tripwires.iter().find(|l| l.id == wire.id);
            let stage = plan.stage.iter().find(|s| s.id == wire.stage);
            let (Some(level), Some(stage)) = (level, stage.and_then(JudgeStage::of)) else {
                return no_judge(OLD_LOCK.to_string());
            };
            judge.wires.push(JudgeWire {
                id: wire.id.clone(),
                stage,
                reference: level.reference,
                max_loss: level.max_loss,
                observed: None,
            });
        }
        Ok(Ok(judge))
    }

    /// Submit a measurement request.
    ///
    /// In a ledger that has goals, a request whose goal has no locked judge is refused first.
    /// Then performs pre-queue checks:
    /// 1. Validates `blind_spot` if named.
    /// 2. Checks changed paths against `pack.editable` BEFORE queueing (refused `path`, M0-T06).
    /// 3. Checks permanent `never_exact` ceiling mark for candidate/stack/release (refused `marked_ceiling`, M0-T05).
    ///
    /// If accepted, creates the series and queues its initial job in state `Queued`.
    pub fn submit_measure(&mut self, req: MeasureRequest) -> Result<JobRecord> {
        self.submit(req, true)
    }

    fn submit(&mut self, mut req: MeasureRequest, gives_verdict: bool) -> Result<JobRecord> {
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

        let (goal, judge) = if self.draft_judge.is_some() {
            (None, Ok(self.draft_judge.clone()))
        } else {
            self.resolve_judge(req.question.as_deref())?
        };
        let (judge, refused) = match judge {
            Ok(judge) => (judge, None),
            // A check runs the gates of the judge when there is one, and needs none.
            Err(_) if !gives_verdict => (None, None),
            Err(refusal) => (None, Some(refusal)),
        };
        let refused = match (refused, &judge) {
            (None, Some(_)) if self.draft_judge.is_none() => {
                self.base_is_not_the_tested_tree(&req.base_commit)?
            }
            (refused, _) => refused,
        };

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
            goal,
            judge,
            ungated: !gives_verdict,
            ended: None,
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

        // No judge, no job (D44).
        if let Some((reason, detail)) = refused {
            let job = make_refused(reason, detail);
            self.state.jobs.insert(job.id.clone(), job.clone());
            self.record_refused_job_in_ledger(&job.id)?;
            self.persist()?;
            return Ok(job);
        }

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
        // A planted case of the suite is the pack's own, and may change what no leg may.
        let disallowed = match self.draft_judge {
            Some(_) => Vec::new(),
            None => check_editable_diff(
                &self.repo_dir,
                &req.base_commit,
                &req.commit_hash,
                &self.pack.editable,
            )?,
        };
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

    /// [`BenchService::build_and_check_job`] for the supervisor, whose loop has other work: it does
    /// not wait for an evaluator that is in use, and a fault of this one job does not end it. The job
    /// is then still `Queued`, or `Refused` with the fault.
    pub fn build_and_check_unless_busy(
        &mut self,
        job_id: &str,
        eval_agent: &EvalAgent,
    ) -> Result<JobRecord> {
        self.waits_for_evaluator = false;
        let built = self.build_if_free(job_id, eval_agent);
        self.waits_for_evaluator = true;
        let (state, refusal) = match built {
            Err(BenchError::EvaluatorBusy) => (JobState::Queued, None),
            Err(
                fault @ (BenchError::Git(_)
                | BenchError::PackContract(_)
                | BenchError::InvalidJob(_)
                | BenchError::ArtifactNotFound(_)
                | BenchError::ArtifactHashMismatch { .. }),
            ) => (JobState::Refused, Some(fault.to_string())),
            other => return other,
        };
        if let Some(fault) = refusal {
            if self.state.jobs[job_id].state == JobState::Queued {
                self.transition_job(job_id, JobState::Building)?;
            }
            self.refuse_job(job_id, RefusalReason::Build, fault)?;
        } else if self.state.jobs[job_id].state != state {
            self.transition_job(job_id, state)?;
        }
        Ok(self.state.jobs[job_id].clone())
    }

    fn build_if_free(&mut self, job_id: &str, eval_agent: &EvalAgent) -> Result<JobRecord> {
        let job = self.state.jobs.get(job_id).cloned();
        let job = job.ok_or_else(|| BenchError::JobNotFound(job_id.to_string()))?;
        let judge = self
            .state
            .series
            .get(&job.series)
            .and_then(|s| s.judge.as_ref());
        let needs_evaluator = self.pack.check.needs == StepNeeds::Evaluator
            || judge.is_some_and(SeriesJudge::needs_evaluator);
        // Asked before the build too: a build whose check cannot run would be made in vain.
        if needs_evaluator {
            drop(self.wait_for_evaluator(&job, eval_agent)?);
        }
        self.build_and_check_job(job_id, eval_agent)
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
        // The programs of the pack are about to run.
        if self.end_if_it_may_not_go_on(&job.series, true)? {
            return Ok(self.state.jobs[job_id].clone());
        }

        // If series already has a pinned artifact (later job of same series), jump `Queued -> Ready`.
        // A series that stopped during its checks has the artifact and not their answer.
        if let Some(ref pinned_hash) = series.artifact {
            let checked = self
                .state
                .artifacts
                .get(pinned_hash)
                .is_some_and(|a| a.exact.is_some())
                && series.judge.as_ref().is_none_or(|j| j.ran);
            if checked && job.state == JobState::Queued && self.artifact_dir(pinned_hash).exists() {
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

        // A name of its own: the build of a bench that was killed may still write into the old one.
        let attempt = format!("{job_id}-{}", Utc::now().timestamp_micros());
        let build_dir = self.home_dir.join("build").join(attempt);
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

        if let Some((reason, detail)) = self.run_judge_stages(&job, &artifact_hash, eval_agent)? {
            self.refuse_job(job_id, reason, detail)?;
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
        if self.end_if_it_may_not_go_on(&self.state.jobs[job_id].series.clone(), true)? {
            return Ok(self.state.jobs[job_id].clone());
        }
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
        if self.end_if_it_may_not_go_on(&self.state.jobs[job_id].series.clone(), true)? {
            return Ok(self.state.jobs[job_id].clone());
        }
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

    /// The hash that a series and its verdicts carry: the judge's lock, or without a goal the
    /// pack's own (D57).
    fn lock_of_series(&self, series: &SeriesRecord) -> String {
        match series.judge {
            Some(ref judge) => judge.lock_hash.clone(),
            None => self.core_pack.judge_lock.clone(),
        }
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
                "judge_lock": self.lock_of_series(&series),
            });
            if let Some(obj) = s_ev.as_object_mut() {
                if let Some(ref g) = series.goal {
                    obj.insert("goal".to_string(), serde_json::json!(g));
                }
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

        // The goal, the judge and its files are what they were (11-goals-and-judges.md §7.2, §7.5),
        // and the owner has not frozen the judge (§7.4).
        if self.end_if_it_may_not_go_on(series_id, true)? {
            return Ok(None);
        }
        if let Some(ref judge) = series.judge {
            if hx_core::is_judge_frozen(&self.ledger, &judge.id)?.is_some() {
                return Ok(None);
            }
        }

        let null_diffs = self.null_history_of_series(&series)?;
        let mut plan = hx_judge::VerdictPlan::from_null_history(
            &null_diffs,
            self.pack.verdict.planned_job_error,
            self.pack.verdict.smallest_gain,
            series.blind_spot.clone(),
        );
        if let Some(ref judge) = series.judge {
            plan.tripwires = judge.wires.iter().map(JudgeWire::spec).collect();
        }
        let trials = self.orient_trials(self.ledger.trials_for_series(series_id)?);
        let verdict = hx_judge::judge(&trials, &plan);

        let (Some(mean), Some(se)) = (verdict.mean, verdict.se) else {
            return Ok(None);
        };

        let v_id = self.ledger.next_id("v")?;
        let judge_lock = self.lock_of_series(&series);
        let mut v_ev = serde_json::json!({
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
        });
        if let (Some(obj), Some(ref goal)) = (v_ev.as_object_mut(), &series.goal) {
            obj.insert("goal".to_string(), serde_json::json!(goal));
        }
        if let (Some(obj), Some(ref wire)) = (v_ev.as_object_mut(), &verdict.tripwire) {
            obj.insert("tripwire".to_string(), serde_json::json!(wire));
        }
        self.ledger.append("verdict.recorded", "bench", v_ev)?;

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
                if self.state.series[&series_id].ended.is_some() {
                    return Ok(self.void_series(series_id));
                }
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
                    return Ok(self.void_series(series_id));
                }
                let Some(price) = self.record_price(&series_id)? else {
                    return Ok(self.void_series(series_id));
                };
                Ok(MeasureSeriesResult::Ceiling {
                    series_id,
                    artifact,
                    claim_id: price.claim_id,
                    mean: price.mean,
                    se: price.se,
                    jobs: done_jobs,
                    spread_provisional: price.spread_provisional,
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
                if let Some(ref judge) = self.state.series[&series_id].judge {
                    if let Some(why) = hx_core::is_judge_frozen(&self.ledger, &judge.id)? {
                        return Err(BenchError::Refused(format!(
                            "judge '{}' is frozen ({why}); it accepts nothing until the owner rules or locks a new version",
                            judge.id
                        )));
                    }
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
                        return Ok(self.void_series(series_id));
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
                    } else if self.state.series[&series_id].ended.is_some() {
                        return Ok(self.void_series(series_id));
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

    /// Records the measured price of a ceiling whose jobs are done, once. `None` when the series may
    /// not go on.
    pub(crate) fn record_price(&mut self, series_id: &str) -> Result<Option<Price>> {
        if self.end_if_it_may_not_go_on(series_id, true)? {
            return Ok(None);
        }
        let series = self.state.series[series_id].clone();
        let trials = self.orient_trials(self.ledger.trials_for_series(series_id)?);
        let (summaries, _) = hx_judge::summarize_jobs(&trials);
        let diffs: Vec<f64> = summaries.iter().map(|s| s.d).collect();
        let mean = hx_judge::exact_mean(&diffs).unwrap_or(0.0);
        let null_diffs = self.null_history_of_series(&series)?;
        let est = hx_judge::compute_job_error(&null_diffs, self.pack.verdict.planned_job_error);
        let se = est.job_error / (diffs.len().max(1) as f64).sqrt();

        let removed_name = series.removes.as_deref().unwrap_or("unspecified");
        let base_id = self.resolve_base_id(&series.base_commit)?;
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
        Ok(Some(Price {
            claim_id,
            mean,
            se,
            spread_provisional: est.spread_provisional,
        }))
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
            let has_ended = self.state.series[series_id].ended.is_some();
            if done_ids.len() >= target_done || has_ended {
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
        self.wait_for_evaluator(job, eval_agent).map(Some)
    }

    fn wait_for_evaluator(
        &self,
        job: &JobRecord,
        eval_agent: &EvalAgent,
    ) -> Result<crate::eval_agent::EvalLockGuard> {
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
        let is_busy = || -> Result<bool> {
            let report = eval_agent.device(Some(probe.as_ref()))?;
            Ok(report.state == DeviceState::Busy)
        };
        loop {
            if !is_busy()? {
                let guard = match self.waits_for_evaluator {
                    true => Some(eval_agent.acquire_lock()?),
                    false => eval_agent.try_acquire_lock()?,
                };
                if let Some(guard) = guard {
                    if !is_busy()? {
                        return Ok(guard);
                    }
                }
            }
            if !self.waits_for_evaluator {
                return Err(BenchError::EvaluatorBusy);
            }
            std::thread::sleep(poll_interval);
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

    /// Runs the gates and the tripwires of the series' judge once on its pinned artifact. Returns
    /// why the job is refused, if it is; the levels of the wires stay with the series.
    fn run_judge_stages(
        &mut self,
        job: &JobRecord,
        artifact_hash: &str,
        eval_agent: &EvalAgent,
    ) -> Result<Option<Refusal>> {
        // A ceiling and a trace give no verdict, and may be wrong on purpose.
        if matches!(job.use_kind, BuildUse::Ceiling | BuildUse::Trace) {
            return self.keep_levels(&job.series, None);
        }
        let Some(judge) = self.state.series[&job.series].judge.clone() else {
            return Ok(None);
        };
        let dir = self.artifact_dir(artifact_hash);
        let run = |stage: &JudgeStage| -> Result<StageAnswer> {
            let _guard = match stage.on_evaluator {
                true => Some(self.wait_for_evaluator(job, eval_agent)?),
                false => None,
            };
            Ok(self.run_judge_stage(stage, &dir))
        };
        let refused = |stage: &JudgeStage, detail: String| {
            Ok(Some((
                RefusalReason::Gate(GateReason::of_stage(&stage.id)),
                detail,
            )))
        };
        for gate in &judge.gates {
            match run(gate)? {
                Ok((true, _)) => {}
                Ok((false, last)) if last.is_empty() => {
                    return refused(gate, format!("gate '{}' said no", gate.id));
                }
                Ok((false, last)) | Err(last) => return refused(gate, last),
            }
        }
        let mut levels = Vec::new();
        for wire in &judge.wires {
            match run(&wire.stage)?.and_then(|answer| wire_level(&wire.stage, &answer)) {
                Ok(level) => levels.push(level),
                Err(why) => {
                    let detail = format!("tripwire '{}' gave no value: {why}", wire.id);
                    return refused(&wire.stage, detail);
                }
            }
        }
        self.keep_levels(&job.series, Some(levels))
    }

    fn keep_levels(&mut self, series: &str, levels: Option<Vec<f64>>) -> Result<Option<Refusal>> {
        let series = self.state.series.get_mut(series);
        if let Some(judge) = series.and_then(|s| s.judge.as_mut()) {
            judge.ran = true;
            for (wire, level) in judge.wires.iter_mut().zip(levels.unwrap_or_default()) {
                wire.observed = Some(level);
            }
            self.persist()?;
        }
        Ok(None)
    }

    /// Runs one stage of a judge on an artifact, in the clean environment of `check`: whether it
    /// ended with 0, and the last line it printed. An end other than 0 or 1 is no answer.
    pub(crate) fn run_judge_stage(&self, stage: &JudgeStage, artifact_dir: &Path) -> StageAnswer {
        let id = &stage.id;
        let exe = self.core_pack.own_program(&stage.cmd)?;
        let output = (|| {
            let scratch = ScratchDir::new("stage")?;
            let mut cmd = Command::new(exe);
            cmd.arg(artifact_dir)
                .current_dir(scratch.path())
                .env_clear()
                .envs(build_step_env(
                    &self.path_var,
                    scratch.path(),
                    &self.pack_dir,
                    None,
                )?)
                .stdin(Stdio::null());
            run_command_with_timeout(cmd, self.pack.check.timeout_s)
        })()
        .map_err(|e| format!("stage '{id}' could not run: {e}"))?;
        let last_line = |bytes: &[u8]| {
            let text = String::from_utf8_lossy(bytes);
            let line = text.lines().rfind(|l| !l.trim().is_empty());
            line.unwrap_or_default().trim().chars().take(400).collect()
        };
        match output.status.code() {
            Some(code @ (0 | 1)) => {
                let mut said: String = last_line(&output.stdout);
                if said.is_empty() {
                    said = last_line(&output.stderr);
                }
                Ok((code == 0, said))
            }
            Some(code) => Err(format!("stage '{id}' ended with code {code}")),
            None => Err(format!("stage '{id}' was stopped before it answered")),
        }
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

/// A refusal before any job runs: the reason and its detail.
type Refusal = (RefusalReason, String);
type OrRefusal<T> = std::result::Result<T, Refusal>;

fn goal_closed(goal: &str, state: &str) -> Refusal {
    (
        RefusalReason::GoalClosed,
        format!("goal '{goal}' is '{state}'; nothing more is measured for it"),
    )
}

/// The price that a ceiling gave.
pub(crate) struct Price {
    pub claim_id: String,
    pub mean: f64,
    pub se: f64,
    pub spread_provisional: bool,
}

/// What the owner reads about a judge that was locked before its pack, its suite and its limits
/// were tied to it. Its old verdicts stay.
const OLD_LOCK: &str = "this judge was locked before packs were tied to it; test and lock it again";

/// Whether a judge was locked before packs were tied to it: it gives no verdict.
pub fn is_old_lock(ledger: &hx_core::Ledger, lock_hash: &str) -> bool {
    let Some(lock) = hx_core::JudgeLock::load(ledger, lock_hash) else {
        return true;
    };
    let report = ledger.read_blob(&lock.report).ok();
    let report = report.and_then(|b| serde_json::from_slice::<JudgeSuiteReport>(&b).ok());
    let names_all_tests = report.is_some_and(|r| r.tests_named() >= SUITE_TESTS.len());
    !names_all_tests || !lock.files.iter().any(|f| f.path == "pack.toml")
}

/// Whether a stage of a judge ended with 0, and its last line. Or why it gave no answer.
pub(crate) type StageAnswer = std::result::Result<(bool, String), String>;

/// The level that a tripwire printed: `{"v":1,"value":N}` on its last line.
pub(crate) fn wire_level(
    stage: &JudgeStage,
    (ok, last): &(bool, String),
) -> std::result::Result<f64, String> {
    let level = serde_json::from_str::<serde_json::Value>(last)
        .ok()
        .filter(|v| *ok && v["v"] == 1)
        .and_then(|v| v["value"].as_f64());
    level.ok_or_else(|| {
        format!(
            "stage '{}' did not print {{\"v\":1,\"value\":N}} on its last line and end with 0",
            stage.id
        )
    })
}

impl JudgeWire {
    /// What the verdict rule reads: a level with no error, higher is better (D44).
    pub(crate) fn spec(&self) -> hx_judge::TripwireSpec {
        hx_judge::TripwireSpec {
            id: self.id.clone(),
            max_loss: self.max_loss,
            reference: self.reference,
            noisy: false,
            null_error: 0.0,
            threshold_se: 2.0,
            lower_is_worse: true,
            observed: self.observed.into_iter().collect(),
        }
    }
}

/// The working gates of a plan that are not the pack's `check`, which runs on every entry anyway.
pub(crate) fn gates_beside_check(
    plan: &hx_core::MeasurementPlan,
    check_cmd: &str,
) -> Vec<JudgeStage> {
    let bare = |cmd: &str| cmd.trim().trim_start_matches("./").to_string();
    plan.stage
        .iter()
        .filter(|s| {
            s.stage_type == hx_core::StageType::Gate && s.part == hx_core::StagePart::Working
        })
        .filter_map(JudgeStage::of)
        .filter(|s| bare(&s.cmd) != bare(check_cmd))
        .collect()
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

pub(crate) fn run_command_with_timeout(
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
