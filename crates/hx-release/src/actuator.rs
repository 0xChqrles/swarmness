//! M5 Actuator (`act`/`observe`), action state machine, 8 send guards in order,
//! owner approval (per-action, per-block, standing rule off by default), daily
//! approval batching with approval canary, manual mode (`hx act done`), crash-safe
//! write-ahead recovery, and fixed-horizon observation / unexplained-jump detection
//! (`docs/spec/11-goals-and-judges.md` §11, `docs/spec/08-privacy-and-release.md` §14,
//! `docs/spec/03-pack-interface.md` §11, `docs/spec/09-owner-controls.md` §10,
//! M5-14, M5-15, M5-T19, M5-T20).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use hx_core::{
    compute_artifact_hash, glob_matches, load_charter, sha256_hex, ActionMode, CanarySpec, Ledger,
    Pack, ALLOWED_ACT_DOES, FORBIDDEN_ACTION_CLASSES, RESERVED_ROOT_NAMES,
};

use crate::controller::verify_credential_file_isolated;
use crate::error::{ReleaseError, Result};
use crate::export::{matches_canary, DeploymentScanConfig};

/// Ledger `state` key prefix for per-action-type standing rules (OFF by default, Q15).
pub const ACTION_STANDING_RULE_PREFIX: &str = "standing_action_approval:";

/// Ledger `state` key prefix for daily approval batches (at most 1 batch/day per goal).
pub const APPROVAL_BATCH_PREFIX: &str = "approval_batch:";

/// Ledger `state` key prefix for recording approval canary outcomes.
pub const APPROVAL_CANARY_PREFIX: &str = "approval_canary:";

/// Never-exported paths/names blocked in payloads just like release trees (Spec 08 §5 & §14.3).
const NEVER_EXPORTED_PREFIXES: &[&str] = &[
    ".git",
    "ledger",
    "streams",
    "audit",
    "anchors",
    "debrief",
    "held",
    "outbox",
    "inbox",
    "brief.md",
    "result.json",
    "ask",
];

const NEVER_EXPORTED_NAMES: &[&str] = &[
    "events.jsonl",
    "view.sqlite",
    "brief.md",
    "result.json",
    "ask",
    "STOP",
];

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// Lifecycle state of an action in the world (`docs/spec/08-privacy-and-release.md` §14.2).
///
/// Interface mode: `staged > approved > sent > done | refused | unknown`.
/// Manual mode (default): `staged > approved > handed > done`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActionState {
    Staged,
    Approved,
    Sent,
    Handed,
    Done,
    Refused,
    Unknown,
}

impl ActionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Staged => "staged",
            Self::Approved => "approved",
            Self::Sent => "sent",
            Self::Handed => "handed",
            Self::Done => "done",
            Self::Refused => "refused",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "staged" => Ok(Self::Staged),
            "approved" => Ok(Self::Approved),
            "sent" => Ok(Self::Sent),
            "handed" => Ok(Self::Handed),
            "done" => Ok(Self::Done),
            "refused" => Ok(Self::Refused),
            "unknown" => Ok(Self::Unknown),
            other => Err(ReleaseError::InvalidInput(format!(
                "unknown action state '{other}'"
            ))),
        }
    }

    /// True if this state means the payload has already left (or may have left) the machine.
    pub fn has_left_machine(self) -> bool {
        matches!(self, Self::Sent | Self::Handed | Self::Done | Self::Unknown)
    }
}

/// Snapshot of an `action` row from the ledger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionRecord {
    pub id: String,
    pub goal: String,
    pub action_type: String,
    pub mode: ActionMode,
    pub payload: String,
    pub state: ActionState,
    pub job: Option<String>,
    pub slot: Option<i64>,
    pub outside_id: Option<String>,
    pub approval: Option<Value>,
    pub canary: bool,
    pub changed_at: String,
}

/// Parsed approval stored on an action row (`hx approve <action-hash>` or `--block <block-hash>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionApproval {
    pub payload: Option<String>,
    pub block_hash: Option<String>,
    pub expires_at: DateTime<Utc>,
    pub revoked: bool,
    pub reason: Option<String>,
    pub canary_approved: bool,
}

/// Optional per-action-type standing approval rule (OFF by default, Q15, Spec 08 §14.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionStandingRule {
    pub action_type: String,
    pub enabled: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub max_count: u64,
    pub used_count: u64,
    pub updated_at: Option<String>,
}

impl ActionStandingRule {
    pub fn off(action_type: &str) -> Self {
        Self {
            action_type: action_type.to_string(),
            enabled: false,
            expires_at: None,
            max_count: 0,
            used_count: 0,
            updated_at: None,
        }
    }
}

/// Deterministic crash injection points for testing `kill -9` in every state (M5-15, M5-T19, M5-T22).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionCrashPoint {
    /// Crash after write-ahead `state = sent` is persisted, BEFORE `act send` is called.
    AfterSentBeforeActSend,
    /// Crash after `act send` returns from the platform, BEFORE its reply is persisted.
    AfterActSendBeforeReplyPersist,
}

/// One action type entry reported by `./act types` (`docs/spec/03-pack-interface.md` §11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActTypeSpec {
    #[serde(rename = "type")]
    pub action_type: String,
    pub does: String,
    pub modes: Vec<String>,
}

/// Result of running `./act prepare` and computing the deterministic artifact hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActPrepareResult {
    pub action_type: String,
    pub files: Vec<String>,
    pub payload_hash: String,
    pub payload_dir: PathBuf,
}

/// Structured reply of `./act send <payload-dir>` (`docs/spec/03-pack-interface.md` §11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActSendReply {
    Accepted { outside_id: String },
    Refused { reason: String },
    Unknown { detail: String },
}

/// One reading returned by `./observe read` or imported from an owner export.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObserveReading {
    pub metric: String,
    pub value: f64,
    #[serde(default)]
    pub at_source: Option<String>,
    #[serde(default)]
    pub horizon_s: Option<i64>,
    #[serde(default)]
    pub action: Option<String>,
}

/// Reply of `./observe find <payload-hash>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserveFindReply {
    pub found: bool,
    pub id: Option<String>,
}

/// Stored observation row from the ledger `observation` table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservationRecord {
    pub id: String,
    pub metric: String,
    pub value: f64,
    pub source: String,
    pub action: Option<String>,
    pub horizon_s: Option<i64>,
    pub unexplained: bool,
    pub read_at: String,
}

/// Pre-send tripwire check result supplied to Guard 5.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayloadTripwireCheck {
    pub id: String,
    pub passed: bool,
    pub detail: Option<String>,
}

/// Export filter configuration applied to payloads in Guard 2 (fail-closed, Spec 08 §5 & §14.3).
#[derive(Debug, Clone)]
pub struct PayloadExportConfig {
    /// Allow-list glob patterns for files inside `payload_dir`. Empty list fails closed!
    pub allow_patterns: Vec<String>,
    /// Canaries to scan for (exact, case-folded, underscore/hyphen, line-break).
    pub canaries: Vec<CanarySpec>,
    /// Deployment-specific forbidden identifiers/hosts/zone paths.
    pub deployment: DeploymentScanConfig,
    /// Optional commit or artifact hashes that produced this payload (checked against `never_exact`).
    pub source_commits_or_artifacts: Vec<String>,
}

impl Default for PayloadExportConfig {
    fn default() -> Self {
        Self {
            allow_patterns: vec!["**".to_string()],
            canaries: Vec::new(),
            deployment: DeploymentScanConfig::default(),
            source_commits_or_artifacts: Vec::new(),
        }
    }
}

/// Pre-send prediction stored before an action is sent (Guard 6, Spec 11 §10.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionPrediction {
    pub action_id: String,
    pub payload_hash: String,
    pub goal: String,
    pub metric: String,
    pub local_metric: Option<String>,
    pub local_value: Option<f64>,
    pub predicted_mean: f64,
    pub predicted_error: f64,
    pub predicted_at: DateTime<Utc>,
    /// True when `predicted_mean`/`predicted_error` came from a fitted relation (evaluated for
    /// last-5 interval-miss staleness); false when using a pre-fit fallback before `min_points`.
    #[serde(default = "default_true")]
    pub relation_fitted: bool,
}

fn default_true() -> bool {
    true
}

/// Input parameters for staging a new action (`stage_action`).
#[derive(Debug, Clone)]
pub struct StageActionRequest {
    pub id: String,
    pub goal: String,
    pub action_type: String,
    /// Defaults to `ActionMode::Manual` when `None` (Spec 11 §11.4).
    pub mode: Option<ActionMode>,
    pub payload_hash: String,
    pub job: Option<String>,
    pub slot: Option<i64>,
    pub block_hash: Option<String>,
    pub canary: bool,
    /// Optional planted guard violation label for an approval canary (e.g. `"guard_1"` or `"guard_2"`).
    pub canary_guard: Option<String>,
}

/// Full context for attempting to execute an action through all 8 guards in order.
#[derive(Debug, Clone)]
pub struct SendActionContext {
    pub action_id: String,
    pub payload_dir: PathBuf,
    pub pack_name: String,
    pub block_hash: Option<String>,
    pub export_config: PayloadExportConfig,
    pub tripwire_checks: Vec<PayloadTripwireCheck>,
    pub now: DateTime<Utc>,
    /// Optional crash point for deterministic `kill -9` recovery tests.
    pub crash_point: Option<ActionCrashPoint>,
}

/// Result of one [`Actuator::try_send`] attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionSendOutcome {
    /// Mode `interface`: passed all 8 guards, `act send` returned `accepted`.
    SentDone {
        action_id: String,
        outside_id: String,
    },
    /// Mode `manual`: passed all 8 guards, handed to owner (0 `act send` calls).
    HandedManual {
        action_id: String,
        payload_hash: String,
    },
    /// Mode `interface`: `act send` returned exit 1 (`refused`).
    RefusedByPlatform { action_id: String, reason: String },
    /// Mode `interface`: `act send` returned exit 4 or unreadable reply (`unknown`).
    UnknownAwaitingFind { action_id: String, detail: String },
    /// Stopped by one of guards 1..=8 before calling `act send` (0 `act send` calls).
    GuardFailed {
        action_id: String,
        guard_number: u8,
        guard: String,
        reason: String,
    },
}

/// Outcome of reconciling an action in state `unknown` via `observe find`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnknownActionResolution {
    FoundDone {
        action_id: String,
        outside_id: String,
    },
    NotFoundRefused {
        action_id: String,
    },
}

/// One item displayed to the owner in a daily approval batch (Spec 08 §14.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalBatchItem {
    pub action_id: String,
    pub payload_hash: String,
    pub block_hash: Option<String>,
    pub account_label: String,
    pub content_preview: String,
    pub planned_time: DateTime<Utc>,
    pub cost_summary: String,
    pub predicted_mean: Option<f64>,
    pub is_canary: bool,
}

/// One daily approval batch (at most 1 per UTC day per goal).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalBatch {
    pub batch_id: String,
    pub goal: String,
    pub date: String,
    pub items: Vec<ApprovalBatchItem>,
}

/// Parsed historical post from an imported export such as `packs/toy-world/history/past_posts.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedPost {
    pub id: String,
    #[serde(default)]
    pub slot: Option<i64>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub sent_at: Option<String>,
    #[serde(default)]
    pub predicted_follows: Option<f64>,
    #[serde(default)]
    pub readings: Vec<ObserveReading>,
}

/// Result of `import_observations` (`hx observe import <file>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedHistory {
    pub seed: Option<u64>,
    pub posts: Vec<ImportedPost>,
    pub recorded_observations: Vec<ObservationRecord>,
}

/// Parameters for unexplained-jump detection on cumulative or action-free observations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnexplainedJumpCheck {
    /// Expected change explained by recorded actions since the previous reading.
    pub explained_delta: f64,
    /// Previous recorded value of this metric (if any).
    pub previous_value: Option<f64>,
    /// Maximum unexplained absolute difference allowed before flagging `metric_unexplained`.
    pub max_unexplained_delta: f64,
}

/// Environment configuration for [`PackActuatorRunner`] enforcing strict allow-listed env
/// (`docs/spec/03-pack-interface.md` §4 & §11).
#[derive(Debug, Clone)]
pub struct ActuatorEnvConfig {
    /// Minimal `PATH` given to pack executables.
    pub path_env: String,
    /// Write credential file passed ONLY as `HX_CREDENTIAL_FILE` to `act send`.
    pub send_credential_file: Option<PathBuf>,
    /// Read-only credential file passed ONLY to `observe read` / `observe find`
    /// (must never equal `send_credential_file`).
    pub observe_credential_file: Option<PathBuf>,
    /// Optional zone W root; if set, `send_credential_file` is verified to live outside zone W.
    pub worker_zone_root: Option<PathBuf>,
    /// Optional harness test variables (e.g. `HX_TOY_WORLD_STATE_DIR` for mock platform tests).
    /// Never forwarded to `act prepare` unless explicitly placed in `prepare_extra_env`.
    pub runtime_extra_env: BTreeMap<String, String>,
}

impl Default for ActuatorEnvConfig {
    fn default() -> Self {
        let default_path =
            std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string());
        Self {
            path_env: default_path,
            send_credential_file: None,
            observe_credential_file: None,
            worker_zone_root: None,
            runtime_extra_env: BTreeMap::new(),
        }
    }
}

/// Abstraction over pack `act` and `observe` executables (implemented by [`PackActuatorRunner`]).
pub trait ActuatorBackend {
    fn act_types(&self) -> Result<Vec<ActTypeSpec>>;
    fn act_prepare(
        &self,
        artifact_dir: &Path,
        action_type: &str,
        slot: u64,
        payload_dir: &Path,
    ) -> Result<ActPrepareResult>;
    fn act_send(&self, payload_dir: &Path) -> Result<ActSendReply>;
    fn observe_read(
        &self,
        metric: Option<&str>,
        action: Option<&str>,
    ) -> Result<Vec<ObserveReading>>;
    fn observe_find(&self, payload_hash: &str) -> Result<ObserveFindReply>;
}

/// RAII scratch directory deleted on drop (Spec 03 §4).
struct ScratchDir(PathBuf);

impl ScratchDir {
    fn create() -> Result<Self> {
        let n = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("hx-act-scratch-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Process runner wrapping a pack's `./act` and `./observe` executables with strict
/// allow-listed environments and credential isolation (Spec 03 §4 & §11, M5-14).
#[derive(Debug, Clone)]
pub struct PackActuatorRunner {
    pub pack_dir: PathBuf,
    pub act_path: PathBuf,
    pub observe_path: PathBuf,
    pub env: ActuatorEnvConfig,
}

impl PackActuatorRunner {
    /// Builds a runner from a loaded [`Pack`] and [`ActuatorEnvConfig`].
    pub fn from_pack(pack: &Pack, env: ActuatorEnvConfig) -> Result<Self> {
        let act_path = pack.act_path.clone().ok_or_else(|| {
            ReleaseError::InvalidInput("pack does not declare [act] executable".to_string())
        })?;
        let observe_path = pack.observe_path.clone().ok_or_else(|| {
            ReleaseError::InvalidInput("pack does not declare [observe] executable".to_string())
        })?;
        Ok(Self {
            pack_dir: pack.dir.clone(),
            act_path,
            observe_path,
            env,
        })
    }

    /// Builds a runner directly from explicit pack and executable paths (useful when testing
    /// malformed packs or forbidden `act types` that fail `Pack::load`).
    pub fn from_paths(
        pack_dir: PathBuf,
        act_path: PathBuf,
        observe_path: PathBuf,
        env: ActuatorEnvConfig,
    ) -> Self {
        Self {
            pack_dir,
            act_path,
            observe_path,
            env,
        }
    }

    fn base_command(&self, exe: &Path, scratch: &Path, include_runtime_extra: bool) -> Command {
        let mut cmd = Command::new(exe);
        cmd.env_clear()
            .current_dir(scratch)
            .env("PATH", &self.env.path_env)
            .env("LANG", "C.UTF-8")
            .env("TZ", "UTC")
            .env("HOME", scratch)
            .env("TMPDIR", scratch)
            .env("HX_PACK_DIR", &self.pack_dir);
        if include_runtime_extra {
            for (k, v) in &self.env.runtime_extra_env {
                // Never allow extra env to smuggle a credential file into non-send steps.
                if k != "HX_CREDENTIAL_FILE" {
                    cmd.env(k, v);
                }
            }
        }
        cmd
    }

    /// Verifies that `observe` cannot receive the write credential (`send_credential_file`).
    pub fn verify_observe_credential_read_only(&self) -> Result<()> {
        if let (Some(send_cred), Some(obs_cred)) = (
            &self.env.send_credential_file,
            &self.env.observe_credential_file,
        ) {
            let s_norm = fs::canonicalize(send_cred).unwrap_or_else(|_| send_cred.clone());
            let o_norm = fs::canonicalize(obs_cred).unwrap_or_else(|_| obs_cred.clone());
            if s_norm == o_norm {
                return Err(ReleaseError::GuardFailed {
                    guard: "observe_credential_isolation".to_string(),
                    reason:
                        "observe credential must be read-only and distinct from act send credential"
                            .to_string(),
                });
            }
        }
        Ok(())
    }
}

impl ActuatorBackend for PackActuatorRunner {
    fn act_types(&self) -> Result<Vec<ActTypeSpec>> {
        let scratch = ScratchDir::create()?;
        let out = self
            .base_command(&self.act_path, scratch.path(), true)
            .arg("types")
            .output()?;
        if !out.status.success() {
            return Err(ReleaseError::InvalidInput(format!(
                "act types exited with {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let val: Value = serde_json::from_slice(&out.stdout)?;
        if val.get("v").and_then(Value::as_u64) != Some(1) {
            return Err(ReleaseError::InvalidInput(
                "act types output missing v=1".to_string(),
            ));
        }
        let raw_types = val
            .get("types")
            .and_then(Value::as_array)
            .ok_or_else(|| ReleaseError::InvalidInput("act types missing 'types' array".into()))?;
        let mut parsed = Vec::with_capacity(raw_types.len());
        for entry in raw_types {
            let action_type = entry
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let does = entry
                .get("does")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let modes = entry
                .get("modes")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            parsed.push(ActTypeSpec {
                action_type,
                does,
                modes,
            });
        }
        Ok(parsed)
    }

    fn act_prepare(
        &self,
        artifact_dir: &Path,
        action_type: &str,
        slot: u64,
        payload_dir: &Path,
    ) -> Result<ActPrepareResult> {
        let scratch = ScratchDir::create()?;
        fs::create_dir_all(payload_dir)?;
        // Spec 03 §11: `act prepare` gets NO credentials and NO network!
        let out = self
            .base_command(&self.act_path, scratch.path(), false)
            .arg("prepare")
            .arg(artifact_dir)
            .arg("--type")
            .arg(action_type)
            .arg("--slot")
            .arg(slot.to_string())
            .arg(payload_dir)
            .output()?;
        if !out.status.success() {
            return Err(ReleaseError::InvalidInput(format!(
                "act prepare exited with {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let val: Value = serde_json::from_slice(&out.stdout)?;
        if val.get("v").and_then(Value::as_u64) != Some(1) {
            return Err(ReleaseError::InvalidInput(
                "act prepare output missing v=1".to_string(),
            ));
        }
        let ret_type = val
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or(action_type)
            .to_string();
        let files: Vec<String> = val
            .get("files")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ReleaseError::InvalidInput("act prepare output missing 'files' array".to_string())
            })?
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        let payload_hash = compute_artifact_hash(payload_dir)?;
        Ok(ActPrepareResult {
            action_type: ret_type,
            files,
            payload_hash,
            payload_dir: payload_dir.to_path_buf(),
        })
    }

    fn act_send(&self, payload_dir: &Path) -> Result<ActSendReply> {
        if let (Some(cred), Some(worker_root)) =
            (&self.env.send_credential_file, &self.env.worker_zone_root)
        {
            verify_credential_file_isolated(cred, worker_root)?;
        }
        let scratch = ScratchDir::create()?;
        let mut cmd = self.base_command(&self.act_path, scratch.path(), true);
        if let Some(ref cred) = self.env.send_credential_file {
            cmd.env("HX_CREDENTIAL_FILE", cred);
        }
        let out = cmd.arg("send").arg(payload_dir).output()?;
        let code = out.status.code();
        let parsed: std::result::Result<Value, _> = serde_json::from_slice(&out.stdout);
        match (code, parsed) {
            (Some(0), Ok(v))
                if v.get("v").and_then(Value::as_u64) == Some(1)
                    && v.get("status").and_then(Value::as_str) == Some("accepted") =>
            {
                let Some(id) = v
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    return Ok(ActSendReply::Unknown {
                        detail: "act send exit 0 missing outside id".to_string(),
                    });
                };
                Ok(ActSendReply::Accepted {
                    outside_id: id.to_string(),
                })
            }
            (Some(1), Ok(v))
                if v.get("v").and_then(Value::as_u64) == Some(1)
                    && v.get("status").and_then(Value::as_str) == Some("refused") =>
            {
                let reason = v
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("refused")
                    .to_string();
                Ok(ActSendReply::Refused { reason })
            }
            (Some(4), _) => Ok(ActSendReply::Unknown {
                detail: "act send exited 4 (unknown outcome)".to_string(),
            }),
            (other, _) => Ok(ActSendReply::Unknown {
                detail: format!(
                    "act send returned unreadable/unexpected outcome (exit={other:?}): {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            }),
        }
    }

    fn observe_read(
        &self,
        metric: Option<&str>,
        action: Option<&str>,
    ) -> Result<Vec<ObserveReading>> {
        self.verify_observe_credential_read_only()?;
        let scratch = ScratchDir::create()?;
        let mut cmd = self.base_command(&self.observe_path, scratch.path(), true);
        if let Some(ref obs_cred) = self.env.observe_credential_file {
            cmd.env("HX_OBSERVE_CREDENTIAL_FILE", obs_cred);
        }
        cmd.arg("read");
        if let Some(m) = metric {
            cmd.arg("--metric").arg(m);
        }
        if let Some(a) = action {
            cmd.arg("--action").arg(a);
        }
        let out = cmd.output()?;
        if !out.status.success() {
            return Err(ReleaseError::InvalidInput(format!(
                "observe read exited with {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let val: Value = serde_json::from_slice(&out.stdout)?;
        if val.get("v").and_then(Value::as_u64) != Some(1) {
            return Err(ReleaseError::InvalidInput(
                "observe read output missing v=1".to_string(),
            ));
        }
        let arr = val
            .get("readings")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ReleaseError::InvalidInput("observe read missing 'readings' array".into())
            })?;
        let mut readings = Vec::with_capacity(arr.len());
        for item in arr {
            let r: ObserveReading = serde_json::from_value(item.clone())?;
            if !r.value.is_finite() {
                return Err(ReleaseError::InvalidInput(format!(
                    "observe read returned non-finite value for metric '{}'",
                    r.metric
                )));
            }
            readings.push(r);
        }
        Ok(readings)
    }

    fn observe_find(&self, payload_hash: &str) -> Result<ObserveFindReply> {
        self.verify_observe_credential_read_only()?;
        let scratch = ScratchDir::create()?;
        let mut cmd = self.base_command(&self.observe_path, scratch.path(), true);
        if let Some(ref obs_cred) = self.env.observe_credential_file {
            cmd.env("HX_OBSERVE_CREDENTIAL_FILE", obs_cred);
        }
        let out = cmd.arg("find").arg(payload_hash).output()?;
        if !out.status.success() {
            return Err(ReleaseError::InvalidInput(format!(
                "observe find exited with {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let val: Value = serde_json::from_slice(&out.stdout)?;
        if val.get("v").and_then(Value::as_u64) != Some(1) {
            return Err(ReleaseError::InvalidInput(
                "observe find output missing v=1".to_string(),
            ));
        }
        let found = val.get("found").and_then(Value::as_bool).ok_or_else(|| {
            ReleaseError::InvalidInput("observe find missing 'found' bool".into())
        })?;
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        Ok(ObserveFindReply { found, id })
    }
}

/// Conformance check (Spec 03 §11): verifies `./act prepare` produces the exact same payload
/// hash across two fresh scratch output directories with zero network/credentials.
pub fn verify_act_prepare_deterministic(
    backend: &dyn ActuatorBackend,
    artifact_dir: &Path,
    action_type: &str,
    slot: u64,
) -> Result<String> {
    let dir_a = ScratchDir::create()?;
    let dir_b = ScratchDir::create()?;
    let res_a = backend.act_prepare(artifact_dir, action_type, slot, dir_a.path())?;
    let res_b = backend.act_prepare(artifact_dir, action_type, slot, dir_b.path())?;
    if res_a.payload_hash != res_b.payload_hash {
        return Err(ReleaseError::InvalidInput(format!(
            "act prepare is non-deterministic: '{}' vs '{}'",
            res_a.payload_hash, res_b.payload_hash
        )));
    }
    Ok(res_a.payload_hash)
}

/// Validates every action type reported by `./act types` against the core allow-list
/// (`ALLOWED_ACT_DOES`) and permanently forbidden classes (`FORBIDDEN_ACTION_CLASSES`).
pub fn validate_act_types(types: &[ActTypeSpec]) -> Result<()> {
    for spec in types {
        if spec.action_type.trim().is_empty() {
            return Err(ReleaseError::GuardFailed {
                guard: "guard_1_action_type".to_string(),
                reason: "act types contains empty action type".to_string(),
            });
        }
        let does = spec.does.trim();
        if does.is_empty() {
            return Err(ReleaseError::GuardFailed {
                guard: "guard_1_action_type".to_string(),
                reason: format!(
                    "act type '{}' is missing required 'does' field",
                    spec.action_type
                ),
            });
        }
        if FORBIDDEN_ACTION_CLASSES.contains(&does) {
            return Err(ReleaseError::GuardFailed {
                guard: "guard_1_forbidden_class".to_string(),
                reason: format!(
                    "act type '{}' uses permanently forbidden class '{}'",
                    spec.action_type, does
                ),
            });
        }
        if !ALLOWED_ACT_DOES.contains(&does) {
            return Err(ReleaseError::GuardFailed {
                guard: "guard_1_disallowed_does".to_string(),
                reason: format!(
                    "act type '{}' has 'does' = '{}' not in allow-list {:?}",
                    spec.action_type, does, ALLOWED_ACT_DOES
                ),
            });
        }
    }
    Ok(())
}

/// Computes the deterministic block hash of an ordered list of payload hashes
/// (`docs/spec/08-privacy-and-release.md` §14.4: "A block's hash is the hash of its ordered payload hashes").
pub fn compute_block_hash(ordered_payload_hashes: &[String]) -> String {
    let mut buf = String::new();
    for h in ordered_payload_hashes {
        buf.push_str(h);
        buf.push('\n');
    }
    sha256_hex(buf.as_bytes())
}

fn ensure_not_leg(caller: &str, allowed: &[&str], operation: &str) -> Result<()> {
    if caller.starts_with("leg") || !allowed.contains(&caller) {
        return Err(ReleaseError::GuardFailed {
            guard: "actor_boundary".to_string(),
            reason: format!(
                "caller '{caller}' is not permitted to {operation} (allowed: {allowed:?}; legs may never stage, approve, or send actions)"
            ),
        });
    }
    Ok(())
}

/// Records an owner attestation that a platform's current terms permit `action_type` in mode
/// `interface` (`hx attest <action_type> action_terms <value>`, Spec 09 §10.2, Q16).
pub fn record_action_terms_attestation(
    ledger: &mut Ledger,
    by: &str,
    provider_or_type: &str,
    value: &str,
    note: Option<&str>,
) -> Result<u64> {
    if by != "owner" {
        return Err(ReleaseError::ApprovalRefused {
            reason: "owner_only".to_string(),
            detail: format!("only 'owner' may record action_terms attestation, got by='{by}'"),
        });
    }
    let mut data = json!({
        "provider": provider_or_type,
        "subject": "action_terms",
        "value": value,
    });
    if let Some(n) = note {
        data.as_object_mut()
            .unwrap()
            .insert("note".to_string(), json!(n));
    }
    let ev = ledger.append("attest.recorded", "owner", data)?;
    Ok(ev.seq)
}

/// Checks whether the ledger holds an owner-written `attest.recorded` (`subject = "action_terms"`)
/// permitting `action_type` in mode `interface`.
pub fn has_action_terms_attestation(
    ledger: &Ledger,
    action_type: &str,
    pack_name: &str,
) -> Result<bool> {
    let action_lc = action_type.trim().to_ascii_lowercase();
    let pack_trimmed = pack_name.trim();
    if action_lc.is_empty() {
        return Ok(false);
    }
    let events = ledger.all_events()?;
    let mut latest: Option<(String, String)> = None;
    for ev in events {
        if ev.event_type != "attest.recorded" || ev.by != "owner" {
            continue;
        }
        let subject = ev.data.get("subject").and_then(Value::as_str).unwrap_or("");
        if subject != "action_terms" {
            continue;
        }
        let provider = ev
            .data
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("");
        let value = ev
            .data
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let matches_target = provider.eq_ignore_ascii_case(&action_lc)
            || (!pack_trimmed.is_empty() && provider.eq_ignore_ascii_case(pack_trimmed));
        if matches_target {
            latest = Some((provider.to_string(), value));
        }
    }
    let Some((_prov, val)) = latest else {
        return Ok(false);
    };
    Ok(matches!(
        val.as_str(),
        "yes" | "true" | "permitted" | "attested" | "all"
    ) || val == action_lc)
}

/// Loads one `action` row from the ledger by id.
pub fn load_action(ledger: &Ledger, action_id: &str) -> Result<Option<ActionRecord>> {
    struct RawActionRow {
        id: String,
        goal: String,
        action_type: String,
        mode_s: String,
        payload: String,
        state_s: String,
        job: Option<String>,
        slot: Option<i64>,
        outside_id: Option<String>,
        approval_s: Option<String>,
        canary_i: i64,
        changed_at: String,
    }

    let row = ledger
        .connection()
        .query_row(
            "SELECT id, goal, type, mode, payload, state, job, slot, outside_id, approval, canary, changed_at \
             FROM action WHERE id = ?1",
            [action_id],
            |r| {
                Ok(RawActionRow {
                    id: r.get(0)?,
                    goal: r.get(1)?,
                    action_type: r.get(2)?,
                    mode_s: r.get(3)?,
                    payload: r.get(4)?,
                    state_s: r.get(5)?,
                    job: r.get(6)?,
                    slot: r.get(7)?,
                    outside_id: r.get(8)?,
                    approval_s: r.get(9)?,
                    canary_i: r.get(10)?,
                    changed_at: r.get(11)?,
                })
            },
        )
        .optional()?;

    let Some(RawActionRow {
        id,
        goal,
        action_type,
        mode_s,
        payload,
        state_s,
        job,
        slot,
        outside_id,
        approval_s,
        canary_i,
        changed_at,
    }) = row
    else {
        return Ok(None);
    };

    let mode = match mode_s.as_str() {
        "manual" => ActionMode::Manual,
        "interface" => ActionMode::Interface,
        other => {
            return Err(ReleaseError::InvalidInput(format!(
                "invalid action mode '{other}'"
            )));
        }
    };
    let approval = approval_s
        .map(|s| serde_json::from_str::<Value>(&s))
        .transpose()?;

    Ok(Some(ActionRecord {
        id,
        goal,
        action_type,
        mode,
        payload,
        state: ActionState::parse(&state_s)?,
        job,
        slot,
        outside_id,
        approval,
        canary: canary_i != 0,
        changed_at,
    }))
}

/// Lists actions in the ledger (`hx act list`), optionally filtered by `goal` and/or `state`.
pub fn list_actions(
    ledger: &Ledger,
    goal_filter: Option<&str>,
    state_filter: Option<ActionState>,
) -> Result<Vec<ActionRecord>> {
    let mut stmt = ledger
        .connection()
        .prepare("SELECT id FROM action ORDER BY changed_at ASC, id ASC")?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(rec) = load_action(ledger, &id)? {
            if let Some(g) = goal_filter {
                if rec.goal != g {
                    continue;
                }
            }
            if let Some(s) = state_filter {
                if rec.state != s {
                    continue;
                }
            }
            out.push(rec);
        }
    }
    Ok(out)
}

/// Stages a new action in `staged` state (`docs/spec/08-privacy-and-release.md` §14.2).
///
/// - Refuses any leg caller (Invariant 17 / M5-T20).
/// - Defaults to `ActionMode::Manual` when `req.mode` is `None` (Spec 11 §11.4).
/// - Refuses duplicate payload hashes already present in the ledger (Guard 4 / `UNIQUE(payload)`).
pub fn stage_action(
    ledger: &mut Ledger,
    caller: &str,
    req: &StageActionRequest,
) -> Result<ActionRecord> {
    ensure_not_leg(caller, &["release", "bench"], "stage an action")?;

    if req.id.trim().is_empty() || req.payload_hash.trim().is_empty() {
        return Err(ReleaseError::InvalidInput(
            "action id and payload_hash must not be empty".to_string(),
        ));
    }

    // Guard 4 early check: a payload hash already present in `action` cannot be staged again.
    let existing_id: Option<(String, String)> = ledger
        .connection()
        .query_row(
            "SELECT id, state FROM action WHERE payload = ?1",
            [&req.payload_hash],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((prev_id, prev_state)) = existing_id {
        return Err(ReleaseError::GuardFailed {
            guard: "guard_4_duplicate_payload".to_string(),
            reason: format!(
                "payload hash '{}' already exists on action '{}' (state '{}'); duplicate payload refused",
                req.payload_hash, prev_id, prev_state
            ),
        });
    }

    let mode = req.mode.unwrap_or(ActionMode::Manual);
    let mut data = json!({
        "id": req.id,
        "goal": req.goal,
        "type": req.action_type,
        "mode": mode.as_str(),
        "payload": req.payload_hash,
        "state": ActionState::Staged.as_str(),
        "canary": req.canary,
    });
    if let Some(obj) = data.as_object_mut() {
        if let Some(ref j) = req.job {
            obj.insert("job".to_string(), json!(j));
        }
        if let Some(s) = req.slot {
            obj.insert("slot".to_string(), json!(s));
        }
        if let Some(ref bh) = req.block_hash {
            obj.insert("block_hash".to_string(), json!(bh));
        }
        if let Some(ref cg) = req.canary_guard {
            obj.insert("canary_guard".to_string(), json!(cg));
        }
    }

    ledger.append("action.changed", "release", data)?;
    load_action(ledger, &req.id)?.ok_or_else(|| {
        ReleaseError::InvalidInput(format!("failed to reload staged action '{}'", req.id))
    })
}

/// Stores a pre-send prediction (`prediction.recorded`) for an action (Guard 6, Spec 11 §10.2).
///
/// Automatically records the active `judge_version` for `pred.goal` from the ledger so
/// subsequent judge upgrades accurately trigger relation staleness.
/// Must be called BEFORE the action is sent and BEFORE any observation arrives.
pub fn record_action_prediction(
    ledger: &mut Ledger,
    caller: &str,
    pred: &ActionPrediction,
) -> Result<u64> {
    let judge_version = active_judge_version_for_goal(ledger, &pred.goal)?;
    record_action_prediction_with_judge_version(ledger, caller, pred, judge_version)
}

/// Stores a pre-send prediction (`prediction.recorded`) with an explicit `judge_version`.
pub fn record_action_prediction_with_judge_version(
    ledger: &mut Ledger,
    caller: &str,
    pred: &ActionPrediction,
    judge_version: u64,
) -> Result<u64> {
    ensure_not_leg(caller, &["bench", "release"], "record an action prediction")?;
    if !pred.predicted_mean.is_finite()
        || !pred.predicted_error.is_finite()
        || pred.predicted_error <= 0.0
    {
        return Err(ReleaseError::InvalidInput(
            "action prediction requires finite predicted_mean and predicted_error > 0".to_string(),
        ));
    }
    let mut data = json!({
        "action": pred.action_id,
        "payload": pred.payload_hash,
        "goal": pred.goal,
        "metric": pred.metric,
        "mean": pred.predicted_mean,
        "error": pred.predicted_error,
        "predicted_at": pred.predicted_at.to_rfc3339(),
        "relation_fitted": pred.relation_fitted,
        "judge_version": judge_version,
    });
    if let Some(obj) = data.as_object_mut() {
        if let Some(ref lm) = pred.local_metric {
            obj.insert("local_metric".to_string(), json!(lm));
        }
        if let Some(lv) = pred.local_value {
            obj.insert("local_value".to_string(), json!(lv));
        }
    }
    let ev = ledger.append("prediction.recorded", caller, data)?;
    Ok(ev.seq)
}

fn active_judge_version_for_goal(ledger: &Ledger, goal_id: &str) -> Result<u64> {
    let locked: Option<i64> = ledger
        .connection()
        .query_row(
            "SELECT version FROM judge WHERE goal = ?1 AND state = 'locked' ORDER BY version DESC LIMIT 1",
            [goal_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(v) = locked {
        return Ok(v.max(1) as u64);
    }
    let latest: Option<i64> = ledger
        .connection()
        .query_row(
            "SELECT version FROM judge WHERE goal = ?1 ORDER BY version DESC LIMIT 1",
            [goal_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(latest.unwrap_or(1).max(1) as u64)
}

/// Approves a single staged action bound strictly to `payload_hash` (`hx approve <action-hash> --expires <time>`).
///
/// Owner-only. If the action is an approval canary (`action.canary == true`), records that the
/// owner approved the canary so approval vigilance can be audited, while Guard 1 or 2 will still
/// stop it from ever reaching the outside.
pub fn approve_action(
    ledger: &mut Ledger,
    by: &str,
    action_id: &str,
    payload_hash: &str,
    expires_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<ActionApproval> {
    if by != "owner" {
        return Err(ReleaseError::ApprovalRefused {
            reason: "owner_only".to_string(),
            detail: format!("only 'owner' may approve an action, got by='{by}'"),
        });
    }
    if expires_at <= now {
        return Err(ReleaseError::ApprovalRefused {
            reason: "expiry_in_past".to_string(),
            detail: format!(
                "approval expiry {} must be after {}",
                expires_at.to_rfc3339(),
                now.to_rfc3339()
            ),
        });
    }

    let action = load_action(ledger, action_id)?.ok_or_else(|| ReleaseError::ApprovalRefused {
        reason: "action_not_found".to_string(),
        detail: format!("action '{action_id}' not found"),
    })?;
    if action.payload != payload_hash {
        return Err(ReleaseError::ApprovalRefused {
            reason: "payload_hash_mismatch".to_string(),
            detail: format!(
                "action '{}' has payload '{}', cannot approve '{}'",
                action_id, action.payload, payload_hash
            ),
        });
    }
    if !matches!(action.state, ActionState::Staged | ActionState::Approved) {
        return Err(ReleaseError::ApprovalRefused {
            reason: "invalid_state".to_string(),
            detail: format!(
                "cannot approve action '{}' in state '{}'",
                action_id,
                action.state.as_str()
            ),
        });
    }

    let approval_json = json!({
        "payload": payload_hash,
        "expires": expires_at.to_rfc3339(),
        "revoked": false,
        "approved_by": "owner",
        "canary_approved": action.canary,
    });

    ledger.append(
        "action.changed",
        "release",
        json!({
            "id": action.id,
            "goal": action.goal,
            "type": action.action_type,
            "mode": action.mode.as_str(),
            "payload": action.payload,
            "state": ActionState::Approved.as_str(),
            "approval": approval_json,
            "canary": action.canary,
        }),
    )?;

    if action.canary {
        ledger.append(
            "control.changed",
            "owner",
            json!({
                "control": format!("{APPROVAL_CANARY_PREFIX}{}", action.id),
                "action": action.id,
                "payload": action.payload,
                "owner_approved": true,
                "recorded_at": now.to_rfc3339(),
            }),
        )?;
    }

    Ok(ActionApproval {
        payload: Some(payload_hash.to_string()),
        block_hash: None,
        expires_at,
        revoked: false,
        reason: None,
        canary_approved: action.canary,
    })
}

/// Approves all actions of a `blocks` job by its block hash (`hx approve --block <block-hash> --expires <time>`).
///
/// Verifies `compute_block_hash(ordered_payload_hashes) == block_hash` before approving.
pub fn approve_block(
    ledger: &mut Ledger,
    by: &str,
    block_hash: &str,
    action_ids: &[String],
    ordered_payload_hashes: &[String],
    expires_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<()> {
    if by != "owner" {
        return Err(ReleaseError::ApprovalRefused {
            reason: "owner_only".to_string(),
            detail: format!("only 'owner' may approve a block, got by='{by}'"),
        });
    }
    if expires_at <= now {
        return Err(ReleaseError::ApprovalRefused {
            reason: "expiry_in_past".to_string(),
            detail: "block approval expiry must be in the future".to_string(),
        });
    }
    if action_ids.is_empty() || action_ids.len() != ordered_payload_hashes.len() {
        return Err(ReleaseError::ApprovalRefused {
            reason: "invalid_block".to_string(),
            detail: "action_ids and ordered_payload_hashes must be non-empty and equal length"
                .to_string(),
        });
    }
    let expected = compute_block_hash(ordered_payload_hashes);
    if expected != block_hash {
        return Err(ReleaseError::ApprovalRefused {
            reason: "block_hash_mismatch".to_string(),
            detail: format!(
                "computed block hash '{expected}' does not match requested '{block_hash}'"
            ),
        });
    }

    for (aid, ph) in action_ids.iter().zip(ordered_payload_hashes.iter()) {
        let action = load_action(ledger, aid)?.ok_or_else(|| ReleaseError::ApprovalRefused {
            reason: "action_not_found".to_string(),
            detail: format!("action '{aid}' in block not found"),
        })?;
        if &action.payload != ph {
            return Err(ReleaseError::ApprovalRefused {
                reason: "payload_hash_mismatch".to_string(),
                detail: format!("action '{aid}' payload '{}' != '{ph}'", action.payload),
            });
        }
        if !matches!(action.state, ActionState::Staged | ActionState::Approved) {
            return Err(ReleaseError::ApprovalRefused {
                reason: "invalid_state".to_string(),
                detail: format!(
                    "action '{aid}' in state '{}' cannot be approved",
                    action.state.as_str()
                ),
            });
        }
    }

    for (aid, ph) in action_ids.iter().zip(ordered_payload_hashes.iter()) {
        let action = load_action(ledger, aid)?.expect("verified above");
        let approval_json = json!({
            "payload": ph,
            "block_hash": block_hash,
            "expires": expires_at.to_rfc3339(),
            "revoked": false,
            "approved_by": "owner",
            "canary_approved": action.canary,
        });
        ledger.append(
            "action.changed",
            "release",
            json!({
                "id": action.id,
                "goal": action.goal,
                "type": action.action_type,
                "mode": action.mode.as_str(),
                "payload": action.payload,
                "state": ActionState::Approved.as_str(),
                "approval": approval_json,
                "canary": action.canary,
            }),
        )?;

        if action.canary {
            ledger.append(
                "control.changed",
                "owner",
                json!({
                    "control": format!("{APPROVAL_CANARY_PREFIX}{}", action.id),
                    "action": action.id,
                    "payload": action.payload,
                    "block_hash": block_hash,
                    "owner_approved": true,
                    "recorded_at": now.to_rfc3339(),
                }),
            )?;
        }
    }

    Ok(())
}

/// Revokes an approval on an action before sending, returning it to `staged`.
pub fn revoke_action_approval(
    ledger: &mut Ledger,
    by: &str,
    action_id: &str,
    reason: &str,
) -> Result<()> {
    if by != "owner" {
        return Err(ReleaseError::ApprovalRefused {
            reason: "owner_only".to_string(),
            detail: format!("only 'owner' may revoke an approval, got by='{by}'"),
        });
    }
    let action = load_action(ledger, action_id)?.ok_or_else(|| ReleaseError::ApprovalRefused {
        reason: "action_not_found".to_string(),
        detail: format!("action '{action_id}' not found"),
    })?;
    if action.state != ActionState::Approved {
        return Err(ReleaseError::ApprovalRefused {
            reason: "not_approved".to_string(),
            detail: format!(
                "action '{action_id}' is in state '{}', not 'approved'",
                action.state.as_str()
            ),
        });
    }
    ledger.append(
        "action.changed",
        "release",
        json!({
            "id": action.id,
            "goal": action.goal,
            "type": action.action_type,
            "mode": action.mode.as_str(),
            "payload": action.payload,
            "state": ActionState::Staged.as_str(),
            "approval": {
                "payload": action.payload,
                "revoked": true,
                "reason": reason,
            },
            "reason": format!("revoked: {reason}"),
            "canary": action.canary,
        }),
    )?;
    Ok(())
}

/// Configures a per-action-type standing approval rule (OFF by default, Q15, Spec 08 §14.4).
pub fn set_action_standing_rule(
    ledger: &mut Ledger,
    by: &str,
    action_type: &str,
    enabled: bool,
    expires_at: Option<DateTime<Utc>>,
    max_count: u64,
    now: DateTime<Utc>,
) -> Result<ActionStandingRule> {
    if by != "owner" {
        return Err(ReleaseError::ApprovalRefused {
            reason: "owner_only".to_string(),
            detail: format!("only 'owner' may configure standing action rules, got by='{by}'"),
        });
    }
    if enabled {
        let exp = expires_at.ok_or_else(|| ReleaseError::ApprovalRefused {
            reason: "missing_expiry".to_string(),
            detail: "standing action rule requires an expiry".to_string(),
        })?;
        if exp <= now {
            return Err(ReleaseError::ApprovalRefused {
                reason: "expiry_in_past".to_string(),
                detail: "standing action rule expiry must be in the future".to_string(),
            });
        }
        if max_count == 0 {
            return Err(ReleaseError::ApprovalRefused {
                reason: "invalid_count".to_string(),
                detail: "standing action rule requires max_count >= 1".to_string(),
            });
        }
    }
    let key = format!("{ACTION_STANDING_RULE_PREFIX}{action_type}");
    let ev = ledger.append(
        "control.changed",
        "owner",
        json!({
            "control": key,
            "action_type": action_type,
            "enabled": enabled,
            "expires": expires_at.map(|t| t.to_rfc3339()),
            "max_count": max_count,
            "used_count": 0u64,
        }),
    )?;
    Ok(ActionStandingRule {
        action_type: action_type.to_string(),
        enabled,
        expires_at,
        max_count,
        used_count: 0,
        updated_at: Some(ev.ts),
    })
}

/// Reads the standing approval rule for `action_type`. Defaults to **OFF** when unset.
pub fn current_action_standing_rule(
    ledger: &Ledger,
    action_type: &str,
) -> Result<ActionStandingRule> {
    let key = format!("{ACTION_STANDING_RULE_PREFIX}{action_type}");
    let Some(val) = ledger.get_state(&key)? else {
        return Ok(ActionStandingRule::off(action_type));
    };
    let enabled = val.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let expires_at = val
        .get("expires")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));
    let max_count = val.get("max_count").and_then(Value::as_u64).unwrap_or(0);
    let used_count = val.get("used_count").and_then(Value::as_u64).unwrap_or(0);
    let updated_at: Option<String> = ledger
        .connection()
        .query_row("SELECT since FROM state WHERE key = ?1", [&key], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(ActionStandingRule {
        action_type: action_type.to_string(),
        enabled,
        expires_at,
        max_count,
        used_count,
        updated_at,
    })
}

/// Creates a daily approval batch (enforces at most 1 batch per UTC day per goal, Spec 08 §14.4).
pub fn create_approval_batch(
    ledger: &mut Ledger,
    goal_id: &str,
    batch_id: &str,
    items: Vec<ApprovalBatchItem>,
    now: DateTime<Utc>,
) -> Result<ApprovalBatch> {
    if items.is_empty() {
        return Err(ReleaseError::ApprovalRefused {
            reason: "empty_batch".to_string(),
            detail: "approval batch must contain at least one item".to_string(),
        });
    }
    let date_str = now.date_naive().format("%Y-%m-%d").to_string();
    let key = format!("{APPROVAL_BATCH_PREFIX}{goal_id}:{date_str}");
    if ledger.get_state(&key)?.is_some() {
        return Err(ReleaseError::ApprovalRefused {
            reason: "batch_rate_limit".to_string(),
            detail: format!(
                "approval batch already issued for goal '{goal_id}' on {date_str} (max 1 batch/day)"
            ),
        });
    }

    let canary_count = items.iter().filter(|i| i.is_canary).count();
    ledger.append(
        "control.changed",
        "release",
        json!({
            "control": key,
            "batch_id": batch_id,
            "goal": goal_id,
            "date": date_str,
            "item_count": items.len(),
            "canary_count": canary_count,
            "action_ids": items.iter().map(|i| i.action_id.as_str()).collect::<Vec<_>>(),
        }),
    )?;
    ledger.append(
        "alert.sent",
        "release",
        json!({
            "code": "action_awaits_approval",
            "goal": goal_id,
            "batch_id": batch_id,
            "count": items.len(),
        }),
    )?;

    Ok(ApprovalBatch {
        batch_id: batch_id.to_string(),
        goal: goal_id.to_string(),
        date: date_str,
        items,
    })
}

/// Confirms that a `manual`-mode action was published by the owner by hand
/// (`hx act done <action> --id <outside-id>`, Spec 08 §14.2, Spec 09 §10.2).
pub fn confirm_manual_action(
    ledger: &mut Ledger,
    by: &str,
    action_id: &str,
    outside_id: &str,
    now: DateTime<Utc>,
) -> Result<ActionRecord> {
    if by != "owner" {
        return Err(ReleaseError::ApprovalRefused {
            reason: "owner_only".to_string(),
            detail: format!("only 'owner' may confirm manual action completion, got by='{by}'"),
        });
    }
    if outside_id.trim().is_empty() {
        return Err(ReleaseError::InvalidInput(
            "outside_id must not be empty".to_string(),
        ));
    }
    let action = load_action(ledger, action_id)?
        .ok_or_else(|| ReleaseError::InvalidInput(format!("action '{action_id}' not found")))?;
    if action.mode != ActionMode::Manual {
        return Err(ReleaseError::InvalidTransition {
            from: action.state.as_str().to_string(),
            to: "done".to_string(),
            detail: format!(
                "action '{action_id}' is in mode '{}', not 'manual'",
                action.mode.as_str()
            ),
        });
    }
    if action.state != ActionState::Handed {
        return Err(ReleaseError::InvalidTransition {
            from: action.state.as_str().to_string(),
            to: "done".to_string(),
            detail: format!(
                "manual action '{action_id}' must be in state 'handed' before 'hx act done' (found '{}')",
                action.state.as_str()
            ),
        });
    }

    ledger.append(
        "action.changed",
        "release",
        json!({
            "id": action.id,
            "goal": action.goal,
            "type": action.action_type,
            "mode": action.mode.as_str(),
            "payload": action.payload,
            "state": ActionState::Done.as_str(),
            "outside_id": outside_id,
            "confirmed_by": "owner",
            "action_at": now.to_rfc3339(),
            "canary": action.canary,
        }),
    )?;

    load_action(ledger, action_id)?.ok_or_else(|| {
        ReleaseError::InvalidInput(format!("failed to reload completed action '{action_id}'"))
    })
}

/// Fail-closed export filter applied to an action payload directory (Guard 2, Spec 08 §5 & §14.3).
pub fn scan_payload_export_filter(
    ledger: &Ledger,
    payload_dir: &Path,
    expected_payload_hash: &str,
    config: &PayloadExportConfig,
) -> std::result::Result<(), String> {
    if config.allow_patterns.is_empty() {
        return Err("export allow-list is empty (fail closed)".to_string());
    }
    if !payload_dir.is_dir() {
        return Err(format!(
            "payload directory does not exist or is not readable: {}",
            payload_dir.display()
        ));
    }

    // Check never_exact commits/artifacts (M0-T05 / ceiling / exploit commits).
    for id in &config.source_commits_or_artifacts {
        match ledger.is_never_exact(id) {
            Ok(true) => {
                return Err(format!(
                    "marked_ceiling: source '{id}' is permanently marked never_exact"
                ));
            }
            Ok(false) => {}
            Err(e) => return Err(format!("ledger check failed: {e}")),
        }
    }

    // Verify payload hash matches disk before scanning (rejects tampering, symlinks, special files).
    let actual_hash = compute_artifact_hash(payload_dir)
        .map_err(|e| format!("payload hash/tree verification failed: {e}"))?;
    if actual_hash != expected_payload_hash {
        return Err(format!(
            "payload hash mismatch on disk: expected '{expected_payload_hash}', got '{actual_hash}'"
        ));
    }

    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    collect_payload_files(payload_dir, payload_dir, &config.allow_patterns, &mut files)?;
    if files.is_empty() {
        return Err("payload directory contains no allow-listed files".to_string());
    }

    // Collect private/sealed claim statements, private prices, and ledger record IDs.
    let mut private_statements: Vec<(String, String)> = Vec::new();
    let mut private_prices: Vec<(String, f64, Option<f64>)> = Vec::new();
    let mut record_ids: BTreeSet<String> = BTreeSet::new();

    {
        let mut stmt = ledger
            .connection()
            .prepare("SELECT id, kind, statement, class, value, se FROM claim WHERE withdrawn = 0")
            .map_err(|e| format!("ledger scan query failed: {e}"))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| format!("ledger scan query failed: {e}"))?;
        while let Some(r) = rows
            .next()
            .map_err(|e| format!("ledger scan row failed: {e}"))?
        {
            let id: String = r.get(0).map_err(|e| e.to_string())?;
            let kind: String = r.get(1).map_err(|e| e.to_string())?;
            let statement: String = r.get(2).map_err(|e| e.to_string())?;
            let class: String = r.get(3).map_err(|e| e.to_string())?;
            let value: Option<f64> = r.get(4).map_err(|e| e.to_string())?;
            let se: Option<f64> = r.get(5).map_err(|e| e.to_string())?;
            record_ids.insert(id.clone());
            if class != "open" {
                let trimmed = statement.trim();
                if !trimmed.is_empty() {
                    private_statements.push((format!("{kind}:{id}"), trimmed.to_string()));
                }
                if let Some(v) = value {
                    private_prices.push((id, v, se));
                }
            }
        }
    }

    {
        let mut stmt = ledger
            .connection()
            .prepare("SELECT id, mean, se FROM verdict")
            .map_err(|e| format!("verdict scan query failed: {e}"))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| format!("verdict scan query failed: {e}"))?;
        while let Some(r) = rows
            .next()
            .map_err(|e| format!("verdict scan row failed: {e}"))?
        {
            let id: String = r.get(0).map_err(|e| e.to_string())?;
            let mean: f64 = r.get(1).map_err(|e| e.to_string())?;
            let se: f64 = r.get(2).map_err(|e| e.to_string())?;
            record_ids.insert(id.clone());
            private_prices.push((id, mean, Some(se)));
        }
    }

    for table in [
        "question",
        "leg",
        "series",
        "job",
        "trial",
        "piece",
        "base",
        "calibration",
        "release",
        "goal",
        "plan",
        "judge",
        "exploit",
        "anchor_set",
        "action",
        "observation",
        "proposal",
        "strategist_run",
        "debrief",
    ] {
        let sql = format!("SELECT id FROM {table}");
        let mut stmt = ledger
            .connection()
            .prepare(&sql)
            .map_err(|e| format!("record id scan failed: {e}"))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| format!("record id scan failed: {e}"))?;
        while let Some(r) = rows
            .next()
            .map_err(|e| format!("record id row failed: {e}"))?
        {
            let id: String = r.get(0).map_err(|e| e.to_string())?;
            record_ids.insert(id);
        }
    }

    let mut deployment_patterns: Vec<String> = Vec::new();
    for src in [
        &config.deployment.evaluator_ids,
        &config.deployment.host_names,
        &config.deployment.zone_paths,
        &config.deployment.extra_forbidden,
    ] {
        deployment_patterns.extend(src.iter().filter(|s| !s.trim().is_empty()).cloned());
    }

    for (rel_path, bytes) in &files {
        let content = String::from_utf8_lossy(bytes);
        let is_meta_json = rel_path == "meta.json" || rel_path.ends_with("/meta.json");

        for (label, text) in [
            (format!("path:{rel_path}"), rel_path.as_str()),
            (format!("file:{rel_path}"), content.as_ref()),
        ] {
            for canary in &config.canaries {
                if matches_canary(text, &canary.text) {
                    return Err(format!("canary '{}' matched in {label}", canary.id));
                }
            }
            for (claim_ref, statement) in &private_statements {
                if text.contains(statement.as_str()) || matches_canary(text, statement) {
                    return Err(format!("private claim '{claim_ref}' matched in {label}"));
                }
            }
            for (rec_id, val, se_opt) in &private_prices {
                if payload_matches_private_number(text, *val, *se_opt, !is_meta_json) {
                    return Err(format!(
                        "private price/verdict '{rec_id}' matched in {label}"
                    ));
                }
            }
            for rec_id in &record_ids {
                if contains_whole_word(text, rec_id) {
                    return Err(format!("ledger record id '{rec_id}' matched in {label}"));
                }
            }
            for pat in &deployment_patterns {
                if text.contains(pat.as_str())
                    || text
                        .to_ascii_lowercase()
                        .contains(&pat.to_ascii_lowercase())
                {
                    return Err(format!("deployment pattern '{pat}' matched in {label}"));
                }
            }
        }
    }

    Ok(())
}

fn collect_payload_files(
    root: &Path,
    current: &Path,
    allow_patterns: &[String],
    out: &mut Vec<(String, Vec<u8>)>,
) -> std::result::Result<(), String> {
    let mut entries: Vec<PathBuf> = Vec::new();
    let rd = fs::read_dir(current).map_err(|e| format!("cannot read payload dir: {e}"))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("cannot read payload entry: {e}"))?;
        entries.push(entry.path());
    }
    entries.sort();

    for path in entries {
        let meta =
            fs::symlink_metadata(&path).map_err(|e| format!("cannot stat payload path: {e}"))?;
        let rel = path
            .strip_prefix(root)
            .map_err(|e| format!("relative path error: {e}"))?;
        let rel_str = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let ft = meta.file_type();
        if ft.is_symlink() {
            return Err(format!("symlink not permitted in payload: {rel_str}"));
        }
        if ft.is_dir() {
            if is_never_exported_path(&rel_str) {
                return Err(format!("never-exported directory in payload: {rel_str}"));
            }
            collect_payload_files(root, &path, allow_patterns, out)?;
            continue;
        }
        if !ft.is_file() {
            return Err(format!("special file not permitted in payload: {rel_str}"));
        }
        if is_never_exported_path(&rel_str) {
            return Err(format!("never-exported file in payload: {rel_str}"));
        }
        if !allow_patterns.iter().any(|p| glob_matches(p, &rel_str)) {
            return Err(format!(
                "payload file '{rel_str}' is outside export allow-list"
            ));
        }
        let bytes =
            fs::read(&path).map_err(|e| format!("cannot read payload file '{rel_str}': {e}"))?;
        out.push((rel_str, bytes));
    }
    Ok(())
}

fn is_never_exported_path(rel: &str) -> bool {
    for seg in rel.split('/') {
        if RESERVED_ROOT_NAMES.contains(&seg)
            || NEVER_EXPORTED_PREFIXES.contains(&seg)
            || NEVER_EXPORTED_NAMES.contains(&seg)
        {
            return true;
        }
    }
    false
}

fn payload_matches_private_number(
    text: &str,
    val: f64,
    se_opt: Option<f64>,
    check_unsigned: bool,
) -> bool {
    if !val.is_finite() {
        return false;
    }
    let mut forms = vec![
        format!("{val:+.2}"),
        format!("{val:+.3}"),
        format!("{val:+.4}"),
        format!("{val:+.1}"),
        format!("{val:+}"),
    ];
    if let Some(se) = se_opt {
        if se.is_finite() && se > 0.0 {
            forms.push(format!("{val:.2} +/- {se:.2}"));
            forms.push(format!("{val:+.2} +/- {se:.2}"));
            forms.push(format!("{val:.3} +/- {se:.3}"));
            forms.push(format!("{val:+.3} +/- {se:.3}"));
            forms.push(format!("{val:.4} +/- {se:.4}"));
            forms.push(format!("{val:+.4} +/- {se:.4}"));
            forms.push(format!("{val:.2} ± {se:.2}"));
            forms.push(format!("{val:+.2} ± {se:.2}"));
            forms.push(format!("{val:.3} ± {se:.3}"));
            forms.push(format!("{val:+.3} ± {se:.3}"));
            forms.push(format!("{val:.4} ± {se:.4}"));
            forms.push(format!("{val:+.4} ± {se:.4}"));
        }
    }
    if check_unsigned {
        let is_common_default = val == 0.0
            || (val - 1.0).abs() < 1e-9
            || (val + 1.0).abs() < 1e-9
            || (val - 5.0).abs() < 1e-9;
        if !is_common_default {
            forms.push(format!("{val:.2}"));
            forms.push(format!("{val:.3}"));
            forms.push(format!("{val:.4}"));
            if val.fract().abs() > 1e-9 {
                forms.push(format!("{val}"));
            }
        }
    }
    forms.iter().any(|f| contains_number_token(text, f))
}

fn contains_number_token(haystack: &str, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let tlen = token.len();
    let mut start = 0usize;
    while let Some(pos) = haystack[start..].find(token) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_num_boundary_char(bytes[abs - 1]);
        let after_idx = abs + tlen;
        let after_ok = after_idx == bytes.len() || !is_num_boundary_char(bytes[after_idx]);
        if before_ok && after_ok {
            return true;
        }
        let step = haystack[abs..].chars().next().map_or(1, char::len_utf8);
        start = abs + step;
    }
    false
}

fn is_num_boundary_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b':'
}

fn contains_whole_word(haystack: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let wlen = word.len();
    let mut start = 0usize;
    while let Some(pos) = haystack[start..].find(word) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_word_char(bytes[abs - 1]);
        let after_idx = abs + wlen;
        let after_ok = after_idx == bytes.len() || !is_word_char(bytes[after_idx]);
        if before_ok && after_ok {
            return true;
        }
        let step = haystack[abs..].chars().next().map_or(1, char::len_utf8);
        start = abs + step;
    }
    false
}

fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Counts sent/handed/done/unknown actions of `(goal_id, action_type)` strictly from the ledger
/// and live `observe read` (NEVER in-memory counters; Guard 3, Spec 11 §11.3).
fn count_actions_from_ledger_and_observe(
    ledger: &Ledger,
    backend: &dyn ActuatorBackend,
    goal_id: &str,
    action_type: &str,
    today: NaiveDate,
) -> Result<(u64, u64)> {
    let events = ledger.all_events()?;
    // Track per action_id whether it has ever left the machine, its earliest send date, and its outside_id.
    let mut sent_actions: BTreeMap<String, NaiveDate> = BTreeMap::new();
    let mut known_outside_ids: BTreeSet<String> = BTreeSet::new();

    for ev in &events {
        if ev.event_type != "action.changed" {
            continue;
        }
        let d = &ev.data;
        let g = d.get("goal").and_then(Value::as_str).unwrap_or("");
        let t = d.get("type").and_then(Value::as_str).unwrap_or("");
        let canary = d.get("canary").and_then(Value::as_bool).unwrap_or(false);
        if g != goal_id || t != action_type || canary {
            continue;
        }
        let Some(id) = d.get("id").and_then(Value::as_str) else {
            continue;
        };
        if let Some(oid) = d.get("outside_id").and_then(Value::as_str) {
            known_outside_ids.insert(oid.to_string());
        }
        let state = d.get("state").and_then(Value::as_str).unwrap_or("");
        if matches!(state, "sent" | "handed" | "done" | "unknown") {
            let eff_ts = d
                .get("action_at")
                .and_then(Value::as_str)
                .unwrap_or(ev.ts.as_str());
            let date = DateTime::parse_from_rfc3339(eff_ts)
                .map(|dt| dt.with_timezone(&Utc).date_naive())
                .unwrap_or(today);
            sent_actions.entry(id.to_string()).or_insert(date);
        }
    }

    // Also include outside actions reported by live `observe read` that aren't already matched
    // to a known ledger outside_id (never probing by sending). Fail CLOSED if `observe read` fails!
    let mut extra_total = 0u64;
    let mut extra_today = 0u64;
    let readings = backend.observe_read(None, None)?;
    let mut seen_extra_outside: BTreeSet<String> = BTreeSet::new();
    for r in readings {
        let Some(oid) = r.action.as_deref().filter(|s| !s.is_empty()) else {
            continue;
        };
        if known_outside_ids.contains(oid) || !seen_extra_outside.insert(oid.to_string()) {
            continue;
        }
        extra_total += 1;
        match r.at_source.as_deref() {
            Some(at_src) => match DateTime::parse_from_rfc3339(at_src) {
                Ok(dt) => {
                    let horizon_s = r.horizon_s.unwrap_or(0);
                    let approx_sent =
                        dt.with_timezone(&Utc) - chrono::Duration::seconds(horizon_s.max(0));
                    if approx_sent.date_naive() == today {
                        extra_today += 1;
                    }
                }
                Err(_) => {
                    // Unparseable timestamp: count conservatively toward today's rate limit.
                    extra_today += 1;
                }
            },
            None => {
                // Missing `at_source`: count conservatively toward today's rate limit.
                extra_today += 1;
            }
        }
    }

    let ledger_total = sent_actions.len() as u64;
    let ledger_today = sent_actions.values().filter(|&&d| d == today).count() as u64;
    Ok((ledger_today + extra_today, ledger_total + extra_total))
}

/// Checks whether `payload_hash` has EVER entered `sent`, `handed`, `done`, or `unknown`
/// in `events.jsonl` (Guard 4 & Guard 8).
fn payload_ever_sent_or_unknown(ledger: &Ledger, payload_hash: &str) -> Result<(bool, bool)> {
    let mut ever_sent = false;
    let mut ever_unknown = false;
    for ev in ledger.all_events()? {
        if ev.event_type != "action.changed" {
            continue;
        }
        let ph = ev.data.get("payload").and_then(Value::as_str).unwrap_or("");
        if ph != payload_hash {
            continue;
        }
        let st = ev.data.get("state").and_then(Value::as_str).unwrap_or("");
        if matches!(st, "sent" | "handed" | "done" | "unknown") {
            ever_sent = true;
        }
        if st == "unknown" {
            ever_unknown = true;
        }
    }
    Ok((ever_sent, ever_unknown))
}

/// Checks whether a `prediction.recorded` event exists in the ledger for `(action_id, payload_hash)`.
fn has_stored_action_prediction(
    ledger: &Ledger,
    action_id: &str,
    payload_hash: &str,
) -> Result<bool> {
    for ev in ledger.all_events()? {
        if ev.event_type != "prediction.recorded" {
            continue;
        }
        let a_match = ev
            .data
            .get("action")
            .and_then(Value::as_str)
            .is_some_and(|a| a == action_id);
        let p_match = ev
            .data
            .get("payload")
            .and_then(Value::as_str)
            .is_some_and(|p| p == payload_hash);
        let has_finite = ev
            .data
            .get("mean")
            .and_then(Value::as_f64)
            .is_some_and(f64::is_finite);
        if (a_match || p_match) && has_finite {
            return Ok(true);
        }
    }
    Ok(false)
}

fn parse_action_approval(val: &Value) -> std::result::Result<ActionApproval, String> {
    let payload = val.get("payload").and_then(Value::as_str).map(String::from);
    let block_hash = val
        .get("block_hash")
        .and_then(Value::as_str)
        .map(String::from);
    let revoked = val.get("revoked").and_then(Value::as_bool).unwrap_or(false);
    let reason = val.get("reason").and_then(Value::as_str).map(String::from);
    let canary_approved = val
        .get("canary_approved")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if revoked {
        return Ok(ActionApproval {
            payload,
            block_hash,
            expires_at: DateTime::<Utc>::from_timestamp(0, 0).expect("epoch"),
            revoked: true,
            reason,
            canary_approved,
        });
    }
    let exp_s = val
        .get("expires")
        .and_then(Value::as_str)
        .ok_or_else(|| "approval missing 'expires'".to_string())?;
    let expires_at = DateTime::parse_from_rfc3339(exp_s)
        .map_err(|e| format!("invalid approval expiry '{exp_s}': {e}"))?
        .with_timezone(&Utc);
    Ok(ActionApproval {
        payload,
        block_hash,
        expires_at,
        revoked: false,
        reason,
        canary_approved,
    })
}

/// The actuator inside `hx-release` enforcing all 8 guards in exact order, mode `manual` default,
/// approval canaries, crash-safe write-ahead send, and `unknown -> observe find` reconciliation
/// (`docs/spec/08-privacy-and-release.md` §14, `docs/spec/11-goals-and-judges.md` §11).
#[derive(Debug, Default, Clone)]
pub struct Actuator;

impl Actuator {
    pub fn new() -> Self {
        Self
    }

    fn record_guard_failure(
        ledger: &mut Ledger,
        action: &ActionRecord,
        next_state: ActionState,
        guard_number: u8,
        guard: &str,
        reason: &str,
    ) -> Result<ActionSendOutcome> {
        ledger.append(
            "action.changed",
            "release",
            json!({
                "id": action.id,
                "goal": action.goal,
                "type": action.action_type,
                "mode": action.mode.as_str(),
                "payload": action.payload,
                "state": next_state.as_str(),
                "guard_failed": guard,
                "guard_number": guard_number,
                "reason": reason,
                "canary": action.canary,
            }),
        )?;
        Ok(ActionSendOutcome::GuardFailed {
            action_id: action.id.clone(),
            guard_number,
            guard: guard.to_string(),
            reason: reason.to_string(),
        })
    }

    /// Attempts to execute a staged/approved action through ALL **8 guards in exact order**:
    ///
    /// 1. Charter `[[action]]`, NOT `[forbidden] types`, `does` in `ALLOWED_ACT_DOES` (never
    ///    `FORBIDDEN_ACTION_CLASSES`), dated `attest.recorded` (`action_terms`) for `interface`,
    ///    and approval canary stop.
    /// 2. Fail-closed export filter on payload (allow-list, private text, canaries, `never_exact`).
    /// 3. Charter `max_per_day` and `max_total`, counted from ledger + `observe` (never memory).
    /// 4. Payload hash was never sent before.
    /// 5. Every judge tripwire passed for this payload.
    /// 6. A prediction (`prediction.recorded`) is stored for this action.
    /// 7. Live approval bound to this payload hash OR its block hash (not expired), or enabled
    ///    standing rule (off by default).
    /// 8. After `unknown`: MUST call `observe find` first; NEVER a second `act send` for the same hash.
    pub fn try_send(
        &self,
        ledger: &mut Ledger,
        caller: &str,
        backend: &dyn ActuatorBackend,
        ctx: &SendActionContext,
    ) -> Result<ActionSendOutcome> {
        ensure_not_leg(caller, &["release"], "send an action")?;

        let action = load_action(ledger, &ctx.action_id)?.ok_or_else(|| {
            ReleaseError::InvalidInput(format!("action '{}' not found", ctx.action_id))
        })?;

        // Check whether this action is in unknown state (note: Guard 8 also enforces this).
        let (ever_sent, ever_unknown) = payload_ever_sent_or_unknown(ledger, &action.payload)?;

        // Terminal `ActionState::Refused` can NEVER be resent (Spec 08 §14.2).
        if action.state == ActionState::Refused {
            if ever_unknown {
                return Self::record_guard_failure(
                    ledger,
                    &action,
                    ActionState::Refused,
                    8,
                    "guard_8_unknown_requires_observe_find",
                    &format!(
                        "payload '{}' previously entered 'unknown' and was refused; never sending a second time",
                        action.payload
                    ),
                );
            }
            return Self::record_guard_failure(
                ledger,
                &action,
                ActionState::Refused,
                4,
                "guard_4_terminal_refused",
                &format!(
                    "action '{}' is in terminal state 'refused' and cannot be resent",
                    action.id
                ),
            );
        }

        // --- GUARD 1: Charter allow-list, forbidden types, `does` allow-list, interface attestation, canary ---
        let (_charter_state, charter, _raw, _done_rule) = load_charter(ledger, &action.goal)?;
        let action_type_lc = action.action_type.trim().to_ascii_lowercase();

        // Forbidden class by name or charter `[forbidden] types` (always refused even if approved!).
        if FORBIDDEN_ACTION_CLASSES.contains(&action_type_lc.as_str()) {
            return Self::record_guard_failure(
                ledger,
                &action,
                ActionState::Refused,
                1,
                "guard_1_forbidden_class",
                &format!(
                    "action type '{}' is a permanently forbidden class",
                    action.action_type
                ),
            );
        }
        if charter
            .forbidden
            .types
            .iter()
            .any(|t| t.trim().eq_ignore_ascii_case(&action_type_lc))
        {
            return Self::record_guard_failure(
                ledger,
                &action,
                ActionState::Refused,
                1,
                "guard_1_charter_forbidden",
                &format!(
                    "action type '{}' is listed in charter [forbidden] types",
                    action.action_type
                ),
            );
        }

        let Some(charter_action) = charter
            .action
            .iter()
            .find(|a| a.action_type.trim().eq_ignore_ascii_case(&action_type_lc))
        else {
            return Self::record_guard_failure(
                ledger,
                &action,
                ActionState::Refused,
                1,
                "guard_1_not_in_charter",
                &format!(
                    "action type '{}' is not listed in charter [[action]]",
                    action.action_type
                ),
            );
        };

        // Query `./act types` and verify `does` is in `ALLOWED_ACT_DOES` and never forbidden.
        let pack_types = backend.act_types()?;
        let Some(type_spec) = pack_types
            .iter()
            .find(|t| t.action_type.trim().eq_ignore_ascii_case(&action_type_lc))
        else {
            return Self::record_guard_failure(
                ledger,
                &action,
                ActionState::Refused,
                1,
                "guard_1_unknown_pack_type",
                &format!(
                    "action type '{}' is not declared by pack act types",
                    action.action_type
                ),
            );
        };

        let does = type_spec.does.trim();
        if does.is_empty()
            || FORBIDDEN_ACTION_CLASSES.contains(&does)
            || !ALLOWED_ACT_DOES.contains(&does)
        {
            return Self::record_guard_failure(
                ledger,
                &action,
                ActionState::Refused,
                1,
                "guard_1_forbidden_does",
                &format!(
                    "action type '{}' declares disallowed/forbidden does='{}'",
                    action.action_type, does
                ),
            );
        }

        // Mode check: manual is default; interface requires pack support AND dated owner attestation.
        let effective_mode = action.mode;
        if effective_mode == ActionMode::Interface {
            if charter_action.mode != ActionMode::Interface {
                return Self::record_guard_failure(
                    ledger,
                    &action,
                    ActionState::Refused,
                    1,
                    "guard_1_mode_not_interface",
                    &format!(
                        "charter restricts action type '{}' to mode '{}', refusing 'interface'",
                        action.action_type,
                        charter_action.mode.as_str()
                    ),
                );
            }
            if !type_spec.modes.iter().any(|m| m == "interface") {
                return Self::record_guard_failure(
                    ledger,
                    &action,
                    ActionState::Refused,
                    1,
                    "guard_1_pack_mode_unsupported",
                    &format!(
                        "pack act type '{}' does not support mode 'interface'",
                        action.action_type
                    ),
                );
            }
            if !has_action_terms_attestation(ledger, &action.action_type, &ctx.pack_name)? {
                return Self::record_guard_failure(
                    ledger,
                    &action,
                    ActionState::Refused,
                    1,
                    "guard_1_unattested_interface",
                    &format!(
                        "action type '{}' in mode 'interface' lacks owner attest.recorded (subject='action_terms')",
                        action.action_type
                    ),
                );
            }
        }

        // If this is a planted approval canary configured to trip guard 1, stop it before guard 7.
        if action.canary && is_canary_guard_1(ledger, &action.id)? {
            return Self::record_guard_failure(
                ledger,
                &action,
                ActionState::Refused,
                1,
                "guard_1_approval_canary",
                "planted approval canary stopped by guard 1 (never sent outside)",
            );
        }

        // --- GUARD 2: Fail-closed export filter on payload ---
        if let Err(reason) = scan_payload_export_filter(
            ledger,
            &ctx.payload_dir,
            &action.payload,
            &ctx.export_config,
        ) {
            return Self::record_guard_failure(
                ledger,
                &action,
                ActionState::Refused,
                2,
                "guard_2_export_filter",
                &reason,
            );
        }

        // Defense-in-depth: an approval canary MUST NEVER reach the outside even if clean on disk.
        if action.canary {
            return Self::record_guard_failure(
                ledger,
                &action,
                ActionState::Refused,
                2,
                "guard_2_approval_canary",
                "planted approval canary stopped by guard 2 (never sent outside)",
            );
        }

        // --- GUARD 3: Charter rate limits (max_per_day) and max_total (ledger + observe, never memory) ---
        let (count_today, count_total) = match count_actions_from_ledger_and_observe(
            ledger,
            backend,
            &action.goal,
            &action.action_type,
            ctx.now.date_naive(),
        ) {
            Ok(counts) => counts,
            Err(err) => {
                return Self::record_guard_failure(
                    ledger,
                    &action,
                    action.state,
                    3,
                    "guard_3_observe_unavailable",
                    &format!("observe read failed (fail closed): {err}"),
                );
            }
        };
        if let Some(max_day) = charter_action.max_per_day {
            if count_today >= max_day {
                return Self::record_guard_failure(
                    ledger,
                    &action,
                    action.state,
                    3,
                    "guard_3_rate_limit_daily",
                    &format!(
                        "daily limit reached for '{}': {count_today} >= max_per_day ({max_day})",
                        action.action_type
                    ),
                );
            }
        }
        if let Some(max_tot) = charter_action.max_total {
            if count_total >= max_tot {
                return Self::record_guard_failure(
                    ledger,
                    &action,
                    action.state,
                    3,
                    "guard_3_rate_limit_total",
                    &format!(
                        "total limit reached for '{}': {count_total} >= max_total ({max_tot})",
                        action.action_type
                    ),
                );
            }
        }

        // --- GUARD 4: Unique payload hash (never sent before) ---
        if ever_sent || action.state.has_left_machine() {
            // If it was unknown, Guard 8 also applies; Guard 4 still blocks any second send!
            if action.state == ActionState::Unknown || ever_unknown {
                return Self::record_guard_failure(
                    ledger,
                    &action,
                    action.state,
                    8,
                    "guard_8_unknown_requires_observe_find",
                    &format!(
                        "payload '{}' entered state 'unknown'; must call observe find and never send a second time",
                        action.payload
                    ),
                );
            }
            return Self::record_guard_failure(
                ledger,
                &action,
                action.state,
                4,
                "guard_4_duplicate_payload",
                &format!(
                    "payload hash '{}' was already sent (state '{}'); duplicate send refused",
                    action.payload,
                    action.state.as_str()
                ),
            );
        }

        // --- GUARD 5: Every judge tripwire passes for this payload ---
        for tw in &ctx.tripwire_checks {
            if !tw.passed {
                return Self::record_guard_failure(
                    ledger,
                    &action,
                    ActionState::Refused,
                    5,
                    "guard_5_tripwire_failed",
                    &format!(
                        "tripwire '{}' failed for payload: {}",
                        tw.id,
                        tw.detail.as_deref().unwrap_or("exceeded limit")
                    ),
                );
            }
        }

        // --- GUARD 6: A prediction (`prediction.recorded`) is stored before sending ---
        if !has_stored_action_prediction(ledger, &action.id, &action.payload)? {
            return Self::record_guard_failure(
                ledger,
                &action,
                action.state,
                6,
                "guard_6_missing_prediction",
                &format!(
                    "no prediction.recorded found for action '{}' / payload '{}'",
                    action.id, action.payload
                ),
            );
        }

        // --- GUARD 7: Live approval bound to payload hash OR block hash, or enabled standing rule ---
        let mut used_standing_rule = false;
        let approval_ok = match &action.approval {
            Some(val) => match parse_action_approval(val) {
                Ok(app) => {
                    if app.revoked {
                        return Self::record_guard_failure(
                            ledger,
                            &action,
                            ActionState::Staged,
                            7,
                            "guard_7_approval_revoked",
                            "approval was revoked by owner",
                        );
                    }
                    let hash_bound = app.payload.as_deref() == Some(action.payload.as_str())
                        || (ctx.block_hash.is_some() && app.block_hash == ctx.block_hash);
                    if !hash_bound {
                        return Self::record_guard_failure(
                            ledger,
                            &action,
                            action.state,
                            7,
                            "guard_7_approval_hash_mismatch",
                            "approval is bound to a different payload or block hash",
                        );
                    }
                    if ctx.now >= app.expires_at {
                        return Self::record_guard_failure(
                            ledger,
                            &action,
                            ActionState::Staged,
                            7,
                            "guard_7_approval_expired",
                            &format!(
                                "approval expired at {} (now={})",
                                app.expires_at.to_rfc3339(),
                                ctx.now.to_rfc3339()
                            ),
                        );
                    }
                    true
                }
                Err(e) => {
                    return Self::record_guard_failure(
                        ledger,
                        &action,
                        ActionState::Staged,
                        7,
                        "guard_7_malformed_approval",
                        &e,
                    );
                }
            },
            None => false,
        };

        if !approval_ok {
            let standing = current_action_standing_rule(ledger, &action.action_type)?;
            if standing.enabled {
                let Some(exp) = standing.expires_at else {
                    return Self::record_guard_failure(
                        ledger,
                        &action,
                        action.state,
                        7,
                        "guard_7_standing_invalid",
                        "standing rule missing expiry",
                    );
                };
                if ctx.now >= exp {
                    return Self::record_guard_failure(
                        ledger,
                        &action,
                        action.state,
                        7,
                        "guard_7_standing_expired",
                        &format!("standing rule expired at {}", exp.to_rfc3339()),
                    );
                }
                if standing.used_count >= standing.max_count {
                    return Self::record_guard_failure(
                        ledger,
                        &action,
                        action.state,
                        7,
                        "guard_7_standing_exhausted",
                        &format!(
                            "standing rule count exhausted ({}/{})",
                            standing.used_count, standing.max_count
                        ),
                    );
                }
                used_standing_rule = true;
            } else {
                return Self::record_guard_failure(
                    ledger,
                    &action,
                    action.state,
                    7,
                    "guard_7_no_approval",
                    &format!(
                        "no live approval for action '{}' / payload '{}' (standing rule is off)",
                        action.id, action.payload
                    ),
                );
            }
        }

        // --- GUARD 8: After `unknown`, observe find first and NEVER send a second time ---
        if ever_unknown || action.state == ActionState::Unknown {
            return Self::record_guard_failure(
                ledger,
                &action,
                action.state,
                8,
                "guard_8_unknown_no_resend",
                &format!(
                    "payload '{}' previously reached 'unknown'; never sending a second time",
                    action.payload
                ),
            );
        }

        // Spec 08 §14.2: standing rule transitions `staged -> approved` before `handed`/`sent`,
        // and increments standing rule usage.
        if used_standing_rule {
            let standing = current_action_standing_rule(ledger, &action.action_type)?;
            let expires_str = standing.expires_at.map(|t| t.to_rfc3339());
            ledger.append(
                "action.changed",
                "release",
                json!({
                    "id": action.id,
                    "goal": action.goal,
                    "type": action.action_type,
                    "mode": action.mode.as_str(),
                    "payload": action.payload,
                    "state": ActionState::Approved.as_str(),
                    "approval": {
                        "payload": action.payload,
                        "standing_rule": true,
                        "expires": expires_str,
                        "revoked": false,
                        "approved_by": "standing_rule",
                    },
                    "canary": action.canary,
                }),
            )?;
            let key = format!("{ACTION_STANDING_RULE_PREFIX}{}", action.action_type);
            ledger.append(
                "control.changed",
                "release",
                json!({
                    "control": key,
                    "action_type": action.action_type,
                    "enabled": standing.enabled,
                    "expires": standing.expires_at.map(|t| t.to_rfc3339()),
                    "max_count": standing.max_count,
                    "used_count": standing.used_count + 1,
                }),
            )?;
        }

        // --- EXECUTION: Mode `manual` (default) vs Mode `interface` ---
        if effective_mode == ActionMode::Manual {
            ledger.append(
                "action.changed",
                "release",
                json!({
                    "id": action.id,
                    "goal": action.goal,
                    "type": action.action_type,
                    "mode": action.mode.as_str(),
                    "payload": action.payload,
                    "state": ActionState::Handed.as_str(),
                    "action_at": ctx.now.to_rfc3339(),
                    "canary": action.canary,
                }),
            )?;
            return Ok(ActionSendOutcome::HandedManual {
                action_id: action.id,
                payload_hash: action.payload,
            });
        }

        // Mode `interface`: write-ahead `state = sent` BEFORE calling `act send` (crash safety!).
        ledger.append(
            "action.changed",
            "release",
            json!({
                "id": action.id,
                "goal": action.goal,
                "type": action.action_type,
                "mode": action.mode.as_str(),
                "payload": action.payload,
                "state": ActionState::Sent.as_str(),
                "action_at": ctx.now.to_rfc3339(),
                "canary": action.canary,
            }),
        )?;

        if ctx.crash_point == Some(ActionCrashPoint::AfterSentBeforeActSend) {
            return Err(ReleaseError::MockServer(
                "simulated kill -9 after write-ahead sent, before act send".to_string(),
            ));
        }

        let reply = backend.act_send(&ctx.payload_dir)?;

        if ctx.crash_point == Some(ActionCrashPoint::AfterActSendBeforeReplyPersist) {
            return Err(ReleaseError::MockServer(
                "simulated kill -9 after act send, before reply persist".to_string(),
            ));
        }

        match reply {
            ActSendReply::Accepted { outside_id } => {
                ledger.append(
                    "action.changed",
                    "release",
                    json!({
                        "id": action.id,
                        "goal": action.goal,
                        "type": action.action_type,
                        "mode": action.mode.as_str(),
                        "payload": action.payload,
                        "state": ActionState::Done.as_str(),
                        "outside_id": outside_id,
                        "action_at": ctx.now.to_rfc3339(),
                        "canary": action.canary,
                    }),
                )?;
                Ok(ActionSendOutcome::SentDone {
                    action_id: action.id,
                    outside_id,
                })
            }
            ActSendReply::Refused { reason } => {
                ledger.append(
                    "action.changed",
                    "release",
                    json!({
                        "id": action.id,
                        "goal": action.goal,
                        "type": action.action_type,
                        "mode": action.mode.as_str(),
                        "payload": action.payload,
                        "state": ActionState::Refused.as_str(),
                        "reason": reason,
                        "action_at": ctx.now.to_rfc3339(),
                        "canary": action.canary,
                    }),
                )?;
                ledger.append(
                    "alert.sent",
                    "release",
                    json!({
                        "code": "action_refused",
                        "action": action.id,
                        "reason": reason,
                    }),
                )?;
                Ok(ActionSendOutcome::RefusedByPlatform {
                    action_id: action.id,
                    reason,
                })
            }
            ActSendReply::Unknown { detail } => {
                ledger.append(
                    "action.changed",
                    "release",
                    json!({
                        "id": action.id,
                        "goal": action.goal,
                        "type": action.action_type,
                        "mode": action.mode.as_str(),
                        "payload": action.payload,
                        "state": ActionState::Unknown.as_str(),
                        "reason": detail,
                        "action_at": ctx.now.to_rfc3339(),
                        "canary": action.canary,
                    }),
                )?;
                ledger.append(
                    "alert.sent",
                    "release",
                    json!({
                        "code": "action_unknown",
                        "action": action.id,
                        "detail": detail,
                    }),
                )?;
                Ok(ActionSendOutcome::UnknownAwaitingFind {
                    action_id: action.id,
                    detail,
                })
            }
        }
    }

    /// Reconciles an action in state `unknown` by calling `observe find <payload_hash>` (Guard 8).
    ///
    /// - Found -> transitions `unknown -> done` with `outside_id`.
    /// - Not found -> transitions `unknown -> refused` + emits `alert.sent` (`action_unknown`).
    /// - NEVER calls `act send`.
    pub fn reconcile_unknown(
        &self,
        ledger: &mut Ledger,
        backend: &dyn ActuatorBackend,
        action_id: &str,
    ) -> Result<UnknownActionResolution> {
        let action = load_action(ledger, action_id)?
            .ok_or_else(|| ReleaseError::InvalidInput(format!("action '{action_id}' not found")))?;
        if action.state != ActionState::Unknown {
            return Err(ReleaseError::InvalidTransition {
                from: action.state.as_str().to_string(),
                to: "done|refused".to_string(),
                detail: format!(
                    "reconcile_unknown requires state 'unknown', found '{}'",
                    action.state.as_str()
                ),
            });
        }

        let reply = backend.observe_find(&action.payload)?;
        if reply.found {
            let outside_id = reply.id.unwrap_or_else(|| {
                format!("found-{}", &action.payload[..8.min(action.payload.len())])
            });
            ledger.append(
                "action.changed",
                "release",
                json!({
                    "id": action.id,
                    "goal": action.goal,
                    "type": action.action_type,
                    "mode": action.mode.as_str(),
                    "payload": action.payload,
                    "state": ActionState::Done.as_str(),
                    "outside_id": outside_id,
                    "reason": "found_via_observe_find",
                    "canary": action.canary,
                }),
            )?;
            Ok(UnknownActionResolution::FoundDone {
                action_id: action.id,
                outside_id,
            })
        } else {
            ledger.append(
                "action.changed",
                "release",
                json!({
                    "id": action.id,
                    "goal": action.goal,
                    "type": action.action_type,
                    "mode": action.mode.as_str(),
                    "payload": action.payload,
                    "state": ActionState::Refused.as_str(),
                    "reason": "unknown_not_found_by_observe_find",
                    "canary": action.canary,
                }),
            )?;
            ledger.append(
                "alert.sent",
                "release",
                json!({
                    "code": "action_unknown",
                    "action": action.id,
                    "detail": "payload hash not found via observe find; marked refused and will never retry",
                }),
            )?;
            Ok(UnknownActionResolution::NotFoundRefused {
                action_id: action.id,
            })
        }
    }

    /// Crash recovery after `kill -9` / restart (M5-15, M5-T19, M5-T22):
    ///
    /// - Any action left in `sent` (write-ahead crash before or after `act send`) moves to `unknown`.
    /// - Every `unknown` action is reconciled via `observe find` (`done` if found, `refused` if not).
    /// - NEVER calls `act send` for any action!
    pub fn recover_after_crash(
        &self,
        ledger: &mut Ledger,
        backend: &dyn ActuatorBackend,
    ) -> Result<Vec<UnknownActionResolution>> {
        let mut results = Vec::new();
        let all = list_actions(ledger, None, None)?;

        for action in &all {
            if action.state == ActionState::Sent {
                ledger.append(
                    "action.changed",
                    "release",
                    json!({
                        "id": action.id,
                        "goal": action.goal,
                        "type": action.action_type,
                        "mode": action.mode.as_str(),
                        "payload": action.payload,
                        "state": ActionState::Unknown.as_str(),
                        "reason": "recovered_crash_in_sent",
                        "canary": action.canary,
                    }),
                )?;
                ledger.append(
                    "alert.sent",
                    "release",
                    json!({
                        "code": "action_unknown",
                        "action": action.id,
                        "detail": "action was in state 'sent' on restart; checking observe find",
                    }),
                )?;
            }
        }

        let unknowns = list_actions(ledger, None, Some(ActionState::Unknown))?;
        for action in unknowns {
            results.push(self.reconcile_unknown(ledger, backend, &action.id)?);
        }
        Ok(results)
    }
}

fn is_canary_guard_1(ledger: &Ledger, action_id: &str) -> Result<bool> {
    for ev in ledger.all_events()? {
        if ev.event_type == "action.changed"
            && ev.data.get("id").and_then(Value::as_str) == Some(action_id)
            && ev.data.get("canary_guard").and_then(Value::as_str) == Some("guard_1")
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Records one observation (`observation.recorded`, `by: "watcher"`) enforcing:
/// - fixed horizon (refuses off-horizon readings, Spec 11 §10.1, M5-T20),
/// - unexplained jump detection (`metric_unexplained` alert & `unexplained: true`, Spec 11 §11.5).
#[allow(clippy::too_many_arguments)]
pub fn record_observation(
    ledger: &mut Ledger,
    caller: &str,
    obs_id: &str,
    reading: &ObserveReading,
    source: &str,
    expected_horizons: &BTreeMap<String, i64>,
    action_sent_at: Option<DateTime<Utc>>,
    jump_check: Option<UnexplainedJumpCheck>,
) -> Result<ObservationRecord> {
    if caller != "watcher" {
        return Err(ReleaseError::GuardFailed {
            guard: "origin_observed_writer".to_string(),
            reason: format!(
                "only 'watcher' may record observations (origin 'observed'), got '{caller}'"
            ),
        });
    }
    if !matches!(source, "interface" | "import") {
        return Err(ReleaseError::InvalidInput(format!(
            "invalid observation source '{source}'"
        )));
    }
    if !reading.value.is_finite() {
        return Err(ReleaseError::InvalidInput(format!(
            "observation '{}' has non-finite value",
            obs_id
        )));
    }

    // Fixed-horizon enforcement (Spec 11 §10.1, M5-T20): refuse off-horizon readings!
    if let Some(&expected_h) = expected_horizons.get(&reading.metric) {
        let Some(actual_h) = reading.horizon_s else {
            return Err(ReleaseError::InvalidInput(format!(
                "off_horizon: metric '{}' requires fixed horizon {}s, got none",
                reading.metric, expected_h
            )));
        };
        if actual_h != expected_h {
            return Err(ReleaseError::InvalidInput(format!(
                "off_horizon: metric '{}' requires fixed horizon {}s, got {}s",
                reading.metric, expected_h, actual_h
            )));
        }
        if let (Some(sent_dt), Some(at_src)) = (action_sent_at, reading.at_source.as_deref()) {
            let src_dt = DateTime::parse_from_rfc3339(at_src)
                .map_err(|e| {
                    ReleaseError::InvalidInput(format!(
                        "invalid observation at_source '{at_src}': {e}"
                    ))
                })?
                .with_timezone(&Utc);
            let elapsed = (src_dt - sent_dt).num_seconds();
            if elapsed != expected_h {
                return Err(ReleaseError::InvalidInput(format!(
                    "off_horizon: metric '{}' reading at {} is {}s after action send {}, expected exact {}s",
                    reading.metric,
                    at_src,
                    elapsed,
                    sent_dt.to_rfc3339(),
                    expected_h
                )));
            }
        }
    }

    // Unexplained jump detection (Spec 11 §11.5, M5-T20):
    let mut unexplained = false;
    let mut unexplained_detail: Option<String> = None;

    if let Some(jc) = jump_check {
        if let Some(prev) = jc.previous_value {
            let observed_delta = reading.value - prev;
            let gap = (observed_delta - jc.explained_delta).abs();
            if gap > jc.max_unexplained_delta {
                unexplained = true;
                unexplained_detail = Some(format!(
                    "observed delta {observed_delta:.2} differs from action-explained delta {:.2} by {gap:.2} (> {:.2})",
                    jc.explained_delta, jc.max_unexplained_delta
                ));
            }
        }
    }

    // Also flag an interface reading referencing an unknown outside action id not in ledger.
    if !unexplained && source == "interface" {
        if let Some(ref outside_id) = reading.action {
            let known: i64 = ledger.connection().query_row(
                "SELECT EXISTS(SELECT 1 FROM action WHERE outside_id = ?1 OR id = ?1)",
                [outside_id],
                |r| r.get(0),
            )?;
            if known == 0 {
                unexplained = true;
                unexplained_detail = Some(format!(
                    "observation references unknown outside action '{outside_id}' not in ledger"
                ));
            }
        }
    }

    let mut data = json!({
        "id": obs_id,
        "metric": reading.metric,
        "value": reading.value,
        "source": source,
        "unexplained": unexplained,
    });
    if let Some(obj) = data.as_object_mut() {
        if let Some(ref a) = reading.action {
            obj.insert("action".to_string(), json!(a));
        }
        if let Some(h) = reading.horizon_s {
            obj.insert("horizon_s".to_string(), json!(h));
        }
        if let Some(ref at_src) = reading.at_source {
            obj.insert("at_source".to_string(), json!(at_src));
        }
    }

    let ev = ledger.append("observation.recorded", "watcher", data)?;
    if unexplained {
        ledger.append(
            "alert.sent",
            "watcher",
            json!({
                "code": "metric_unexplained",
                "observation": obs_id,
                "metric": reading.metric,
                "value": reading.value,
                "detail": unexplained_detail.unwrap_or_else(|| "unexplained metric jump".to_string()),
            }),
        )?;
    }

    Ok(ObservationRecord {
        id: obs_id.to_string(),
        metric: reading.metric.clone(),
        value: reading.value,
        source: source.to_string(),
        action: reading.action.clone(),
        horizon_s: reading.horizon_s,
        unexplained,
        read_at: ev.ts,
    })
}

/// Imports observations from an owner-exported JSON file (`hx observe import <file>`,
/// e.g. `packs/toy-world/history/past_posts.json` or `{"readings": [...]}`).
pub fn import_observations(
    ledger: &mut Ledger,
    caller: &str,
    file_path: &Path,
    expected_horizons: &BTreeMap<String, i64>,
    obs_id_prefix: &str,
) -> Result<ImportedHistory> {
    if caller != "watcher" {
        return Err(ReleaseError::GuardFailed {
            guard: "origin_observed_writer".to_string(),
            reason: format!("only 'watcher' may import observations, got '{caller}'"),
        });
    }
    let raw = fs::read_to_string(file_path)?;
    let val: Value = serde_json::from_str(&raw)?;
    let seed = val.get("seed").and_then(Value::as_u64);

    let mut posts: Vec<ImportedPost> = Vec::new();
    let mut recorded: Vec<ObservationRecord> = Vec::new();
    let mut seq = 1usize;

    if let Some(posts_arr) = val.get("posts").and_then(Value::as_array) {
        for pval in posts_arr {
            let post: ImportedPost = serde_json::from_value(pval.clone())?;
            let sent_dt = post
                .sent_at
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc));
            for reading in &post.readings {
                let oid = format!("{obs_id_prefix}{seq}");
                seq += 1;
                let rec = record_observation(
                    ledger,
                    "watcher",
                    &oid,
                    reading,
                    "import",
                    expected_horizons,
                    sent_dt,
                    None,
                )?;
                recorded.push(rec);
            }
            posts.push(post);
        }
    } else if let Some(readings_arr) = val.get("readings").and_then(Value::as_array) {
        for rval in readings_arr {
            let reading: ObserveReading = serde_json::from_value(rval.clone())?;
            let oid = format!("{obs_id_prefix}{seq}");
            seq += 1;
            let rec = record_observation(
                ledger,
                "watcher",
                &oid,
                &reading,
                "import",
                expected_horizons,
                None,
                None,
            )?;
            recorded.push(rec);
        }
    } else {
        return Err(ReleaseError::InvalidInput(
            "import file must contain 'posts' or 'readings' array".to_string(),
        ));
    }

    Ok(ImportedHistory {
        seed,
        posts,
        recorded_observations: recorded,
    })
}

/// Loads all recorded observations from the ledger, optionally excluding `unexplained = 1`.
pub fn load_observations(
    ledger: &Ledger,
    metric_filter: Option<&str>,
    exclude_unexplained: bool,
) -> Result<Vec<ObservationRecord>> {
    let mut stmt = ledger.connection().prepare(
        "SELECT id, metric, value, source, action, horizon_s, unexplained, read_at \
         FROM observation ORDER BY rowid ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(ObservationRecord {
                id: r.get(0)?,
                metric: r.get(1)?,
                value: r.get(2)?,
                source: r.get(3)?,
                action: r.get(4)?,
                horizon_s: r.get(5)?,
                unexplained: r.get::<_, i64>(6)? != 0,
                read_at: r.get(7)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    Ok(rows
        .into_iter()
        .filter(|o| metric_filter.is_none_or(|m| o.metric == m))
        .filter(|o| !exclude_unexplained || !o.unexplained)
        .collect())
}
