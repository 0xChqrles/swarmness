//! Shared types, hashing, allow-listed environments, path matching, and filesystem helpers
//! for the measuring service (`hx-bench`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use thiserror::Error;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Reserved root names in a leg clone that no editable pattern may match (01-architecture.md §7.2).
pub const RESERVED_ROOT_NAMES: &[&str] = &["ask", "brief.md", "result.json", "outbox", "inbox"];

/// Explicit vendor API-key variable names refused in addition to substring matching (D30, 06-adapters.md §2.1).
pub const EXPLICIT_API_KEY_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_API_KEY",
    "CODEX_API_KEY",
    "AGY_API_KEY",
];

/// Errors produced by `hx-bench` components.
#[derive(Debug, Error)]
pub enum BenchError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("core/ledger error: {0}")]
    Core(#[from] hx_core::HxCoreError),

    #[error("judge error: {0}")]
    Judge(#[from] hx_judge::JudgeError),

    #[error("calibration error: {0}")]
    Calibration(#[from] hx_judge::CalibrationError),

    #[error("invalid pack configuration: {0}")]
    InvalidPack(String),

    #[error("artifact hash mismatch: expected {expected}, got {actual}")]
    ArtifactHashMismatch { expected: String, actual: String },

    #[error("artifact not found: {0}")]
    ArtifactNotFound(String),

    #[error("invalid job specification: {0}")]
    InvalidJob(String),

    #[error("invalid state transition from {from:?} to {to:?}")]
    InvalidTransition { from: JobState, to: JobState },

    #[error("job not found: {0}")]
    JobNotFound(String),

    #[error("git error: {0}")]
    Git(String),

    #[error("pack contract error: {0}")]
    PackContract(String),

    #[error("evaluator unavailable: {0}")]
    EvaluatorUnavailable(String),

    #[error("the evaluator is in use")]
    EvaluatorBusy,

    #[error("invalid attestation: {0}")]
    InvalidAttestation(String),

    #[error("environment policy violation: {0}")]
    EnvViolation(String),

    #[error("adapter error: {0}")]
    Adapter(#[from] hx_adapters::AdapterError),

    #[error("another supervisor instance already holds the lockfile")]
    SupervisorAlreadyRunning,

    #[error("control request refused: {0}")]
    Refused(String),

    #[error("{0}")]
    SupervisorSilent(String),

    /// The request was taken up and never answered: it may have been carried out.
    #[error("{0}")]
    ResultUnknown(String),
}

/// The words of an error without what they are called inside hx.
pub fn plain(e: BenchError) -> String {
    match e {
        BenchError::Refused(words) | BenchError::Git(words) => words,
        BenchError::Adapter(e) => e.to_string(),
        other => other.to_string(),
    }
}

/// Result alias for `hx-bench`.
pub type Result<T> = std::result::Result<T, BenchError>;

/// Score direction in `pack.toml` (03-pack-interface.md §2.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ScoreDirection {
    #[default]
    Higher,
    Lower,
}

impl ScoreDirection {
    /// Orient a raw pack score so that "higher is better" for `hx-judge` and ceiling deltas.
    pub fn orient_score(self, score: f64) -> f64 {
        match self {
            Self::Higher => score,
            Self::Lower => -score,
        }
    }

    /// Orient an optional raw pack score so that "higher is better".
    pub fn orient_opt(self, score: Option<f64>) -> Option<f64> {
        score.map(|s| self.orient_score(s))
    }
}

/// Validate a strict job identifier (`[A-Za-z0-9_-]{1,64}`) to prevent path traversal.
pub fn validate_job_id(job_id: &str) -> Result<()> {
    if job_id.is_empty()
        || job_id.len() > 64
        || !job_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(BenchError::InvalidJob(format!(
            "invalid job_id '{job_id}': must match [A-Za-z0-9_-]{{1,64}}"
        )));
    }
    Ok(())
}

/// Validate a D20 neutral arm name (`a`, `b`, or `c`).
pub fn validate_d20_arm_name(name: &str) -> Result<()> {
    if !matches!(name, "a" | "b" | "c") {
        return Err(BenchError::InvalidJob(format!(
            "invalid arm name '{name}': expected one of 'a', 'b', 'c'"
        )));
    }
    Ok(())
}

/// Returns true if `s` is a valid 64-character lowercase hexadecimal SHA-256 digest.
pub fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Returns true if `s` is a valid 40-character hexadecimal git commit SHA.
pub fn is_valid_git_sha40(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Returns true if `s` is a valid 7..=40-character hexadecimal git commit SHA.
pub fn is_valid_git_hex_sha(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Truncate a UTF-8 string to at most `max_bytes` bytes without splitting a multi-byte character.
pub fn truncate_str_chars(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    &s[..idx]
}

/// Host requirement for a pack step (03-pack-interface.md §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepNeeds {
    None,
    Toolchain,
    AnyGpu,
    Evaluator,
}

/// Protocol clock mode (03-pack-interface.md §2.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolClock {
    #[default]
    Real,
    Virtual,
}

/// Pack metadata table `[pack]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackMeta {
    pub name: String,
    #[serde(default)]
    pub score_direction: ScoreDirection,
    #[serde(default)]
    pub unit: Option<String>,
    pub source: String,
    pub contract: String,
    pub rules: String,
    #[serde(default)]
    pub subsystems: Vec<String>,
}

/// Pack step configuration (`[build]`, `[check]`, `[run]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepConfig {
    pub cmd: String,
    pub needs: StepNeeds,
    #[serde(default)]
    pub timeout_s: Option<u64>,
}

/// Official evaluator configuration `[official]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfficialConfig {
    pub cmd: String,
    pub max_in_flight: u32,
    #[serde(default)]
    pub min_seconds_between_calls: Option<u64>,
}

/// Protocol constants `[protocol]` (03-pack-interface.md §2.2).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolConfig {
    pub version: u32,
    pub rounds: u32,
    pub lead_in: u32,
    pub start_age_s: f64,
    pub age_tolerance_s: f64,
    #[serde(default)]
    pub start_temp_max_c: Option<f64>,
    #[serde(default)]
    pub gate_timeout_s: Option<f64>,
    #[serde(default)]
    pub clock: ProtocolClock,
}

/// Verdict constants `[verdict]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerdictConfig {
    pub smallest_gain: f64,
    pub planned_job_error: f64,
}

/// Standing counters `[counters]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CountersConfig {
    #[serde(default)]
    pub standing: Vec<String>,
}

/// Known instrument blind spot `[[blind_spot]]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlindSpotConfig {
    pub id: String,
    pub text: String,
}

/// Export configuration `[export]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportConfig {
    pub allow: Vec<String>,
    #[serde(default)]
    pub notes_template: Option<String>,
}

/// Optional `[judge]` table (M0-12 / D57: M0 only accepts `kind = "program"`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgeTable {
    #[serde(default = "default_judge_kind")]
    pub kind: String,
    #[serde(default)]
    pub lock: Option<String>,
    #[serde(default)]
    pub editable: Vec<String>,
}

fn default_judge_kind() -> String {
    "program".to_string()
}

/// Parsed representation of `pack.toml` (03-pack-interface.md §2.2).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackConfig {
    pub editable: Vec<String>,
    pub pack: PackMeta,
    pub build: StepConfig,
    pub check: StepConfig,
    pub run: StepConfig,
    pub official: OfficialConfig,
    pub protocol: ProtocolConfig,
    pub verdict: VerdictConfig,
    #[serde(default)]
    pub counters: CountersConfig,
    #[serde(default)]
    pub blind_spot: Vec<BlindSpotConfig>,
    pub export: ExportConfig,
    #[serde(default)]
    pub judge: Option<JudgeTable>,
}

impl PackConfig {
    /// Load and validate `pack.toml` via `hx_core::Pack::load` (single source of truth).
    pub fn load_from_dir(pack_dir: &Path) -> Result<Self> {
        let core_pack = hx_core::Pack::load(pack_dir, None)
            .map_err(|e| BenchError::InvalidPack(e.to_string()))?;
        Self::from_core_pack(&core_pack)
    }

    /// Convert a validated `hx_core::Pack` into `PackConfig`.
    pub fn from_core_pack(core_pack: &hx_core::Pack) -> Result<Self> {
        let m = &core_pack.manifest;
        let parse_needs = |s: &str| -> Result<StepNeeds> {
            match s {
                "none" => Ok(StepNeeds::None),
                "toolchain" => Ok(StepNeeds::Toolchain),
                "any_gpu" => Ok(StepNeeds::AnyGpu),
                "evaluator" => Ok(StepNeeds::Evaluator),
                other => Err(BenchError::InvalidPack(format!(
                    "invalid step needs '{other}'"
                ))),
            }
        };
        let score_direction = match m.pack.score_direction.as_str() {
            "lower" => ScoreDirection::Lower,
            _ => ScoreDirection::Higher,
        };
        let clock = match m.protocol.clock.as_str() {
            "virtual" => ProtocolClock::Virtual,
            _ => ProtocolClock::Real,
        };
        let cfg = Self {
            editable: m.editable.clone(),
            pack: PackMeta {
                name: m.pack.name.clone(),
                score_direction,
                unit: m.pack.unit.clone(),
                source: m.pack.source.clone(),
                contract: m.pack.contract.clone(),
                rules: m.pack.rules.clone(),
                subsystems: m.pack.subsystems.clone(),
            },
            build: StepConfig {
                cmd: m.build.cmd.clone(),
                needs: parse_needs(&m.build.needs)?,
                timeout_s: m.build.timeout_s,
            },
            check: StepConfig {
                cmd: m.check.cmd.clone(),
                needs: parse_needs(&m.check.needs)?,
                timeout_s: m.check.timeout_s,
            },
            run: StepConfig {
                cmd: m.run.cmd.clone(),
                needs: parse_needs(&m.run.needs)?,
                timeout_s: m.run.timeout_s,
            },
            official: OfficialConfig {
                cmd: m.official.cmd.clone(),
                max_in_flight: m.official.max_in_flight,
                min_seconds_between_calls: m.official.min_seconds_between_calls,
            },
            protocol: ProtocolConfig {
                version: m.protocol.version as u32,
                rounds: m.protocol.rounds,
                lead_in: m.protocol.lead_in,
                start_age_s: m.protocol.start_age_s,
                age_tolerance_s: m.protocol.age_tolerance_s,
                start_temp_max_c: m.protocol.start_temp_max_c,
                gate_timeout_s: m.protocol.gate_timeout_s,
                clock,
            },
            verdict: VerdictConfig {
                smallest_gain: m.verdict.smallest_gain,
                planned_job_error: m.verdict.planned_job_error,
            },
            counters: CountersConfig {
                standing: m
                    .counters
                    .as_ref()
                    .map(|c| c.standing.clone())
                    .unwrap_or_default(),
            },
            blind_spot: m
                .blind_spot
                .iter()
                .map(|b| BlindSpotConfig {
                    id: b.id.clone(),
                    text: b.text.clone(),
                })
                .collect(),
            export: ExportConfig {
                allow: m.export.allow.clone(),
                notes_template: m.export.notes_template.clone(),
            },
            judge: m.judge.as_ref().map(|j| JudgeTable {
                kind: j.kind.clone(),
                lock: j.lock.clone(),
                editable: j.editable.clone(),
            }),
        };
        cfg.validate(&core_pack.dir)?;
        Ok(cfg)
    }

    /// Validate pack configuration rules (03-pack-interface.md §2.4, M0-12).
    pub fn validate(&self, pack_dir: &Path) -> Result<()> {
        if let Some(ref judge) = self.judge {
            if judge.kind != "program" {
                return Err(BenchError::InvalidPack(format!(
                    "unsupported judge kind '{}': M0 accepts 'program' only",
                    judge.kind
                )));
            }
        }
        if !matches!(self.run.needs, StepNeeds::Evaluator | StepNeeds::None) {
            return Err(BenchError::InvalidPack(format!(
                "run.needs must be 'evaluator' or 'none', got {:?}",
                self.run.needs
            )));
        }
        if self.protocol.rounds == 0 || !self.protocol.rounds.is_multiple_of(2) {
            return Err(BenchError::InvalidPack(format!(
                "protocol.rounds must be a positive even integer, got {}",
                self.protocol.rounds
            )));
        }
        if self.protocol.start_temp_max_c.is_some() && self.protocol.gate_timeout_s.is_none() {
            return Err(BenchError::InvalidPack(
                "protocol.gate_timeout_s is required when protocol.start_temp_max_c is set"
                    .to_string(),
            ));
        }
        if self.export.allow.is_empty() {
            return Err(BenchError::InvalidPack(
                "export.allow must not be empty".to_string(),
            ));
        }
        validate_editable_patterns(&self.editable)?;
        validate_editable_patterns(&self.export.allow)?;

        for (step, cmd) in [
            ("build", &self.build.cmd),
            ("check", &self.check.cmd),
            ("run", &self.run.cmd),
            ("official", &self.official.cmd),
        ] {
            let exe = pack_dir.join(cmd);
            if !exe.exists() {
                return Err(BenchError::InvalidPack(format!(
                    "pack executable for '{step}' does not exist: {}",
                    exe.display()
                )));
            }
            #[cfg(unix)]
            {
                let meta = fs::metadata(&exe)?;
                if meta.permissions().mode() & 0o111 == 0 {
                    return Err(BenchError::InvalidPack(format!(
                        "pack executable for '{step}' is not executable: {}",
                        exe.display()
                    )));
                }
            }
        }

        Ok(())
    }

    /// Returns whether a blind spot id is declared in this pack.
    pub fn has_blind_spot(&self, id: &str) -> bool {
        self.blind_spot.iter().any(|b| b.id == id)
    }
}

/// Role of an arm inside a D20 job (02-data-model.md §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArmRole {
    Base,
    Copy,
    Candidate,
    Ceiling,
    Trace,
    Panel,
}

impl ArmRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Copy => "copy",
            Self::Candidate => "candidate",
            Self::Ceiling => "ceiling",
            Self::Trace => "trace",
            Self::Panel => "panel",
        }
    }
}

impl From<ArmRole> for hx_judge::ArmRole {
    fn from(r: ArmRole) -> Self {
        match r {
            ArmRole::Base => hx_judge::ArmRole::Base,
            ArmRole::Copy => hx_judge::ArmRole::Copy,
            ArmRole::Candidate => hx_judge::ArmRole::Candidate,
            ArmRole::Ceiling => hx_judge::ArmRole::Ceiling,
            ArmRole::Trace => hx_judge::ArmRole::Trace,
            ArmRole::Panel => hx_judge::ArmRole::Panel,
        }
    }
}

/// Specification of one arm in a job (02-data-model.md §3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArmSpec {
    /// Neutral arm name (`a`, `b`, `c`).
    pub name: String,
    pub role: ArmRole,
    /// Full lowercase hex SHA-256 artifact hash.
    pub artifact: String,
    /// Expected code path reported by healthy trials of this build.
    #[serde(default)]
    pub expected_path: Option<String>,
}

/// Purpose / kind of build or measurement request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildUse {
    Base,
    Candidate,
    Ceiling,
    Trace,
    Panel,
    Stack,
    Release,
}

impl BuildUse {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Candidate | Self::Stack | Self::Release => "candidate",
            Self::Ceiling => "ceiling",
            Self::Trace => "trace",
            Self::Panel => "panel",
        }
    }
}

/// Job states (02-data-model.md §10.1, 04-measuring-service.md §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Building,
    Checking,
    Ready,
    Running,
    Done,
    Refused,
    Void,
}

impl JobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Building => "building",
            Self::Checking => "checking",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Done => "done",
            Self::Refused => "refused",
            Self::Void => "void",
        }
    }

    /// Returns true if the job state is terminal (`done`, `refused`, or `void`).
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Refused | Self::Void)
    }

    /// Returns true if transitioning from `self` to `next` is permitted by 02-data-model.md §10.1.
    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Queued, Self::Building)
                | (Self::Queued, Self::Ready)
                | (Self::Building, Self::Checking)
                | (Self::Building, Self::Refused)
                | (Self::Building, Self::Queued)
                | (Self::Checking, Self::Ready)
                | (Self::Checking, Self::Refused)
                | (Self::Checking, Self::Queued)
                | (Self::Ready, Self::Running)
                | (Self::Running, Self::Done)
                | (Self::Running, Self::Void)
                | (Self::Running, Self::Ready)
        )
    }
}

/// Reasons a job or request can be refused (02-data-model.md §8.8, 04-measuring-service.md §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalReason {
    Path,
    Build,
    Exactness,
    MarkedCeiling,
    BlindSpot,
    /// The ledger has goals and this work belongs to none of them.
    NoCharter,
    /// The goal has no locked judge that can give a verdict here.
    NoJudge,
    GoalClosed,
    /// A file of the judge's lock changed on disk.
    LockMismatch,
    /// A gate of the judge failed on this entry.
    #[serde(untagged)]
    Gate(GateReason),
}

/// The reason of a failed gate, `gate:<stage id>` (`11-goals-and-judges.md` §5.3).
///
/// The few words that a process meets are kept for its life, so that a reason stays a plain word
/// like the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct GateReason(&'static str);

impl GateReason {
    pub fn of_stage(stage_id: &str) -> Self {
        Self::interned(format!("gate:{stage_id}"))
    }

    fn interned(word: String) -> Self {
        static WORDS: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
        let mut words = WORDS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(known) = words.get(word.as_str()) {
            return Self(known);
        }
        let word: &'static str = Box::leak(word.into_boxed_str());
        words.insert(word);
        Self(word)
    }
}

impl<'de> Deserialize<'de> for GateReason {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let word = String::deserialize(deserializer)?;
        if word.starts_with("gate:") {
            Ok(Self::interned(word))
        } else {
            Err(serde::de::Error::custom(format!(
                "unknown refusal reason '{word}'"
            )))
        }
    }
}

impl RefusalReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoCharter => "no_charter",
            Self::NoJudge => "no_judge",
            Self::GoalClosed => "goal_closed",
            Self::LockMismatch => "lock_mismatch",
            Self::Gate(gate) => gate.0,
            Self::Path => "path",
            Self::Build => "build",
            Self::Exactness => "exactness",
            Self::MarkedCeiling => "marked_ceiling",
            Self::BlindSpot => "blind_spot",
        }
    }
}

/// Faults that void a job (D21, 04-measuring-service.md §6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoidReason {
    ForeignProcess,
    TemperatureGate,
    FallbackPath,
    MissingTrial,
    UnequalProcessAge,
}

impl VoidReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ForeignProcess => "foreign_process",
            Self::TemperatureGate => "temperature_gate",
            Self::FallbackPath => "fallback_path",
            Self::MissingTrial => "missing_trial",
            Self::UnequalProcessAge => "unequal_process_age",
        }
    }
}

/// Record of an unknown process observed on the evaluator device (02-data-model.md §5.5, M0-T09).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignSighting {
    pub what: String,
    pub from_s: f64,
    pub to_s: f64,
}

/// Stored trial record (02-data-model.md §5.5 & §7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrialRecord {
    pub job: String,
    pub index: u32,
    pub arm: String,
    pub role: ArmRole,
    pub artifact: String,
    pub lead_in: bool,
    #[serde(default)]
    pub interrupted: bool,
    pub ok: bool,
    pub score: Option<f64>,
    pub process_age_s: Option<f64>,
    pub setup_s: Option<f64>,
    pub path: Option<String>,
    pub start_temp_c: Option<f64>,
    pub seconds: Option<f64>,
    #[serde(default)]
    pub counters: Option<serde_json::Value>,
    #[serde(default)]
    pub telemetry: Option<serde_json::Value>,
    pub started_at: DateTime<Utc>,
}

/// Construct the D20 palindromic execution order (02-data-model.md §3.2, 04-measuring-service.md §6.2).
///
/// Lead-in runs arm `"a"`, followed by `rounds` palindromic passes over `["a", "b", "c"]`
/// and `["c", "b", "a"]`.
pub fn build_d20_order(rounds: u32, lead_in: u32) -> Result<Vec<String>> {
    if rounds == 0 || !rounds.is_multiple_of(2) {
        return Err(BenchError::InvalidJob(format!(
            "D20 requires a positive even number of rounds, got {rounds}"
        )));
    }
    let mut order = Vec::with_capacity((lead_in + rounds * 3) as usize);
    for _ in 0..lead_in {
        order.push("a".to_string());
    }
    for round in 0..rounds {
        if round % 2 == 0 {
            order.push("a".to_string());
            order.push("b".to_string());
            order.push("c".to_string());
        } else {
            order.push("c".to_string());
            order.push("b".to_string());
            order.push("a".to_string());
        }
    }
    Ok(order)
}

/// Compute lowercase hexadecimal SHA-256 of bytes.
pub fn hash_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Compute lowercase hexadecimal SHA-256 of a file.
pub fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Compute the manifest SHA-256 of an artifact directory (02-data-model.md §2).
///
/// Manifest format: sorted lines of `<relative-posix-path>\0<exec-bit:0|1>\0<sha256>\n`,
/// matching `hx-core` and `packs/toy`. Refuses symlinks so artifacts cannot escape their directory.
pub fn compute_artifact_hash(dir: &Path) -> Result<String> {
    let manifest = build_artifact_manifest(dir)?;
    Ok(hash_bytes(manifest.as_bytes()))
}

/// Build the deterministic manifest string for an artifact directory.
pub fn build_artifact_manifest(dir: &Path) -> Result<String> {
    let mut entries: Vec<(String, bool, String)> = Vec::new();
    collect_manifest_entries(dir, dir, &mut entries)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut manifest = String::new();
    for (rel, exec, digest) in entries {
        let exec_bit = if exec { '1' } else { '0' };
        manifest.push_str(&format!("{rel}\0{exec_bit}\0{digest}\n"));
    }
    Ok(manifest)
}

fn collect_manifest_entries(
    root: &Path,
    current: &Path,
    out: &mut Vec<(String, bool, String)>,
) -> Result<()> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return Err(BenchError::InvalidJob(format!(
                "symlink not allowed in artifact directory: {}",
                path.display()
            )));
        }
        if meta.is_dir() {
            collect_manifest_entries(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| BenchError::Io(io::Error::other(e)))?;
            let rel_posix = path_to_posix(rel);
            #[cfg(unix)]
            let is_exec = meta.permissions().mode() & 0o111 != 0;
            #[cfg(not(unix))]
            let is_exec = false;
            let digest = hash_file(&path)?;
            out.push((rel_posix, is_exec, digest));
        } else {
            return Err(BenchError::InvalidJob(format!(
                "special file not allowed in artifact directory: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Every file below `root`, as sorted relative paths, without what version control and caches leave
/// there. A link is one entry and is not followed.
pub fn files_under(root: &Path) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    let mut open = vec![root.to_path_buf()];
    while let Some(dir) = open.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_leftover = matches!(name.as_str(), ".git" | ".DS_Store" | "__pycache__")
                || name.ends_with(".pyc")
                || name.ends_with("_cache");
            if is_leftover {
                continue;
            }
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                open.push(path);
            } else if let Ok(rel) = path.strip_prefix(root) {
                out.insert(path_to_posix(rel));
            }
        }
    }
    Ok(out)
}

/// Whether two paths hold the same file: its bytes and whether it can be executed. Links are equal
/// when they point to the same place.
pub fn is_same_file(a: &Path, b: &Path) -> bool {
    let look = |p: &Path| -> io::Result<(bool, Vec<u8>)> {
        let meta = fs::symlink_metadata(p)?;
        if meta.file_type().is_symlink() {
            let to = fs::read_link(p)?.to_string_lossy().into_owned();
            return Ok((false, format!("link to {to}").into_bytes()));
        }
        #[cfg(unix)]
        let is_exec = meta.permissions().mode() & 0o100 != 0;
        #[cfg(not(unix))]
        let is_exec = false;
        Ok((is_exec, fs::read(p)?))
    };
    matches!((look(a), look(b)), (Ok(a), Ok(b)) if a == b)
}

/// Convert a relative path to forward-slash normalized string.
pub fn path_to_posix(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Copy a directory tree into `dst` (refusing symlinks) leaving directories writable until finalized.
pub fn copy_dir_writable(src: &Path, dst: &Path) -> Result<()> {
    copy_dir_recursive(src, dst)
}

/// Copy a directory tree into `dst` (which must not exist yet), refusing symlinks,
/// and mark all copied files and directories read-only.
pub fn copy_dir_readonly(src: &Path, dst: &Path) -> Result<()> {
    copy_dir_recursive(src, dst)?;
    set_tree_readonly(dst)?;
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let meta = fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_symlink() {
            return Err(BenchError::InvalidJob(format!(
                "symlink not allowed while copying artifact: {}",
                src_path.display()
            )));
        }
        let dst_path = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path)?;
            #[cfg(unix)]
            {
                let mode = if meta.permissions().mode() & 0o111 != 0 {
                    0o755
                } else {
                    0o644
                };
                fs::set_permissions(&dst_path, fs::Permissions::from_mode(mode))?;
            }
        } else {
            return Err(BenchError::InvalidJob(format!(
                "special file not allowed while copying artifact: {}",
                src_path.display()
            )));
        }
    }
    Ok(())
}

/// Recursively set files to read-only (`0o555` if executable, `0o444` otherwise) and dirs to `0o555`.
pub fn set_tree_readonly(root: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let meta = fs::symlink_metadata(root)?;
        if meta.is_dir() {
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                set_tree_readonly(&entry.path())?;
            }
            fs::set_permissions(root, fs::Permissions::from_mode(0o555))?;
        } else if meta.is_file() {
            let mode = if meta.permissions().mode() & 0o111 != 0 {
                0o555
            } else {
                0o444
            };
            fs::set_permissions(root, fs::Permissions::from_mode(mode))?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = root;
    }
    Ok(())
}

/// Restore owner write permissions recursively so read-only trees can be deleted cleanly.
pub fn restore_writable_recursive(root: &Path) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        let meta = fs::symlink_metadata(root)?;
        if meta.is_dir() {
            fs::set_permissions(root, fs::Permissions::from_mode(0o755))?;
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                restore_writable_recursive(&entry.path())?;
            }
        } else if meta.is_file() {
            let mode = if meta.permissions().mode() & 0o111 != 0 {
                0o755
            } else {
                0o644
            };
            fs::set_permissions(root, fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}

/// Force-remove a directory tree even if files/subdirs inside it were marked read-only.
pub fn remove_tree_force(root: &Path) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    restore_writable_recursive(root)?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// RAII scratch directory deleted automatically on drop (even if read-only files were created).
pub struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    pub fn new(prefix: &str) -> Result<Self> {
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let ts = Utc::now().timestamp_nanos_opt().unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("hx-bench-{prefix}-{}-{ts}-{n}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = remove_tree_force(&self.path);
    }
}

/// Atomically write raw bytes to `path` via temp file + sync + rename.
/// Removes the temporary file on any I/O failure so `.tmp` files never leak.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| BenchError::Io(io::Error::other("path has no parent directory")))?;
    fs::create_dir_all(parent)?;
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{n}", std::process::id()));
    let write_res: io::Result<()> = (|| {
        let mut f = File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(BenchError::Io(err));
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(BenchError::Io(err));
    }
    Ok(())
}

#[cfg(unix)]
mod unix_open_flags {
    pub const O_RDONLY: i32 = 0;

    #[cfg(target_os = "macos")]
    pub const O_NONBLOCK: i32 = 0x0004;
    #[cfg(target_os = "macos")]
    pub const O_NOFOLLOW: i32 = 0x0100;
    #[cfg(target_os = "macos")]
    pub const O_DIRECTORY: i32 = 0x0010_0000;

    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "x86")))]
    pub const O_NONBLOCK: i32 = 0o4000;
    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "x86")))]
    pub const O_NOFOLLOW: i32 = 0o400000;
    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "x86")))]
    pub const O_DIRECTORY: i32 = 0o200000;

    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    pub const O_NONBLOCK: i32 = 0o4000;
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    pub const O_NOFOLLOW: i32 = 0o100000;
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    pub const O_DIRECTORY: i32 = 0o40000;

    #[cfg(not(any(
        target_os = "macos",
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "x86",
                target_arch = "aarch64",
                target_arch = "arm"
            )
        )
    )))]
    pub const O_NONBLOCK: i32 = 0x0004;
    #[cfg(not(any(
        target_os = "macos",
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "x86",
                target_arch = "aarch64",
                target_arch = "arm"
            )
        )
    )))]
    pub const O_NOFOLLOW: i32 = 0x0100;
    #[cfg(not(any(
        target_os = "macos",
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "x86",
                target_arch = "aarch64",
                target_arch = "arm"
            )
        )
    )))]
    pub const O_DIRECTORY: i32 = 0x0002_0000;
}

/// Refuse if `path` exists as a symlink (`symlink_metadata`). Missing paths are allowed.
pub fn ensure_not_symlink(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(BenchError::Refused(format!(
                    "symlink refused at {}",
                    path.display()
                )));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(BenchError::Io(e)),
    }
}

/// Verify that `root` and every existing path component from `root` down to `path` is not a symlink,
/// and (when `path` exists) that its canonical path stays strictly inside `canonicalize(root)`.
pub fn verify_contained_no_symlinks(root: &Path, path: &Path) -> Result<()> {
    ensure_not_symlink(root)?;
    let rel = path.strip_prefix(root).map_err(|_| {
        BenchError::Refused(format!(
            "path {} is outside root {}",
            path.display(),
            root.display()
        ))
    })?;
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                cur.push(seg);
                ensure_not_symlink(&cur)?;
            }
            Component::CurDir => {}
            _ => {
                return Err(BenchError::Refused(format!(
                    "disallowed path component in {}",
                    path.display()
                )));
            }
        }
    }
    if path.exists() {
        let canon_root = fs::canonicalize(root)?;
        let canon_path = fs::canonicalize(path)?;
        if !canon_path.starts_with(&canon_root) {
            return Err(BenchError::Refused(format!(
                "path {} escapes root {}",
                path.display(),
                root.display()
            )));
        }
    }
    Ok(())
}

/// Open a regular file safely with `O_NOFOLLOW | O_NONBLOCK` and verify via `fstat` (`File::metadata`)
/// that the opened descriptor is a regular file (never a symlink, FIFO, device, or directory).
pub fn open_regular_file_nofollow(path: &Path) -> Result<File> {
    let file = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(unix_open_flags::O_NOFOLLOW | unix_open_flags::O_NONBLOCK)
                .open(path)
                .map_err(|e| {
                    if e.raw_os_error() == Some(62) || e.raw_os_error() == Some(40) {
                        // ELOOP on macOS (62) or Linux (40)
                        BenchError::Refused(format!("symlink refused at {}", path.display()))
                    } else {
                        BenchError::Io(e)
                    }
                })?
        }
        #[cfg(not(unix))]
        {
            ensure_not_symlink(path)?;
            File::open(path)?
        }
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(BenchError::Refused(format!(
            "non-regular file refused at {}",
            path.display()
        )));
    }
    Ok(file)
}

/// Open a directory descriptor safely with `O_DIRECTORY | O_NOFOLLOW | O_NONBLOCK` and verify via `fstat`.
pub fn open_dir_nofollow(path: &Path) -> Result<File> {
    let dir = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(
                    unix_open_flags::O_DIRECTORY
                        | unix_open_flags::O_NOFOLLOW
                        | unix_open_flags::O_NONBLOCK,
                )
                .open(path)
                .map_err(|e| {
                    if e.raw_os_error() == Some(62) || e.raw_os_error() == Some(40) {
                        BenchError::Refused(format!(
                            "symlink directory refused at {}",
                            path.display()
                        ))
                    } else {
                        BenchError::Io(e)
                    }
                })?
        }
        #[cfg(not(unix))]
        {
            ensure_not_symlink(path)?;
            File::open(path)?
        }
    };
    let meta = dir.metadata()?;
    if !meta.is_dir() {
        return Err(BenchError::Refused(format!(
            "non-directory refused at {}",
            path.display()
        )));
    }
    Ok(dir)
}

/// Open a single-component child regular file inside an already-opened directory descriptor
/// via `openat(dir_fd, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK)` + `fstat` (`S_ISREG`).
#[cfg(unix)]
pub fn openat_regular_file_nofollow(dir: &File, file_name: &str) -> Result<File> {
    use std::ffi::CString;
    use std::os::unix::io::{AsRawFd, FromRawFd};

    if file_name.is_empty()
        || file_name == "."
        || file_name == ".."
        || file_name.contains('/')
        || file_name.contains('\0')
    {
        return Err(BenchError::Refused(format!(
            "invalid single-component filename '{file_name}'"
        )));
    }
    let c_name = CString::new(file_name)
        .map_err(|_| BenchError::Refused(format!("invalid filename '{file_name}'")))?;

    extern "C" {
        fn openat(dirfd: i32, pathname: *const i8, flags: i32, ...) -> i32;
    }

    let flags =
        unix_open_flags::O_RDONLY | unix_open_flags::O_NOFOLLOW | unix_open_flags::O_NONBLOCK;
    // SAFETY: `dir.as_raw_fd()` is a valid open directory fd and `c_name` is a NUL-terminated C string.
    let fd = unsafe { openat(dir.as_raw_fd(), c_name.as_ptr(), flags) };
    if fd < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(62) || err.raw_os_error() == Some(40) {
            return Err(BenchError::Refused(format!(
                "symlink refused for '{file_name}'"
            )));
        }
        return Err(BenchError::Io(err));
    }
    // SAFETY: `fd` was just returned by `openat` and is exclusively owned here.
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(BenchError::Refused(format!(
            "non-regular file refused for '{file_name}'"
        )));
    }
    Ok(file)
}

/// Open a single-component child directory inside an already-opened directory descriptor
/// via `openat(dir_fd, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_NONBLOCK)` + `fstat` (`S_ISDIR`).
#[cfg(unix)]
pub fn openat_dir_nofollow(dir: &File, dir_name: &str) -> Result<File> {
    use std::ffi::CString;
    use std::os::unix::io::{AsRawFd, FromRawFd};

    if dir_name.is_empty()
        || dir_name == "."
        || dir_name == ".."
        || dir_name.contains('/')
        || dir_name.contains('\0')
    {
        return Err(BenchError::Refused(format!(
            "invalid single-component dirname '{dir_name}'"
        )));
    }
    let c_name = CString::new(dir_name)
        .map_err(|_| BenchError::Refused(format!("invalid dirname '{dir_name}'")))?;

    extern "C" {
        fn openat(dirfd: i32, pathname: *const i8, flags: i32, ...) -> i32;
    }

    let flags = unix_open_flags::O_RDONLY
        | unix_open_flags::O_DIRECTORY
        | unix_open_flags::O_NOFOLLOW
        | unix_open_flags::O_NONBLOCK;
    // SAFETY: `dir.as_raw_fd()` is a valid open directory fd and `c_name` is a NUL-terminated C string.
    let fd = unsafe { openat(dir.as_raw_fd(), c_name.as_ptr(), flags) };
    if fd < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(62) || err.raw_os_error() == Some(40) {
            return Err(BenchError::Refused(format!(
                "symlink directory refused for '{dir_name}'"
            )));
        }
        return Err(BenchError::Io(err));
    }
    // SAFETY: `fd` was just returned by `openat` and is exclusively owned here.
    let sub = unsafe { File::from_raw_fd(fd) };
    let meta = sub.metadata()?;
    if !meta.is_dir() {
        return Err(BenchError::Refused(format!(
            "non-directory refused for '{dir_name}'"
        )));
    }
    Ok(sub)
}

/// Read an already-opened regular `File` up to `max_bytes`, failing if the file exceeds `max_bytes`.
pub fn read_open_file_bounded(file: File, max_bytes: usize) -> Result<Vec<u8>> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(BenchError::Refused(
            "refused reading non-regular file".to_string(),
        ));
    }
    if meta.len() > max_bytes as u64 {
        return Err(BenchError::Refused(format!(
            "file exceeds maximum allowed size of {max_bytes} bytes"
        )));
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes).min(65_536));
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(BenchError::Refused(format!(
            "file exceeds maximum allowed size of {max_bytes} bytes"
        )));
    }
    Ok(buf)
}

/// Safely open and read a regular file bounded to `max_bytes`, refusing symlinks and special files.
pub fn read_file_bounded_nofollow(path: &Path, max_bytes: usize) -> Result<Vec<u8>> {
    let file = open_regular_file_nofollow(path)?;
    read_open_file_bounded(file, max_bytes)
}

/// Safely open and read a UTF-8 regular file bounded to `max_bytes`, refusing symlinks and special files.
pub fn read_to_string_bounded_nofollow(path: &Path, max_bytes: usize) -> Result<String> {
    let bytes = read_file_bounded_nofollow(path, max_bytes)?;
    String::from_utf8(bytes)
        .map_err(|e| BenchError::Io(io::Error::new(io::ErrorKind::InvalidData, e)))
}

/// Open a path strictly contained under `root` by walking directory descriptors with `openat`
/// (`O_DIRECTORY | O_NOFOLLOW | O_NONBLOCK`) and opening the final regular file with `O_NOFOLLOW | O_NONBLOCK`.
pub fn open_contained_regular_file(root: &Path, path: &Path) -> Result<File> {
    verify_contained_no_symlinks(root, path)?;
    let rel = path.strip_prefix(root).map_err(|_| {
        BenchError::Refused(format!(
            "path {} is outside root {}",
            path.display(),
            root.display()
        ))
    })?;
    let components: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            Component::CurDir => None,
            _ => Some("..".to_string()),
        })
        .collect();
    if components.is_empty() || components.iter().any(|c| c == "..") {
        return Err(BenchError::Refused(format!(
            "invalid relative path {}",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        let mut dir = open_dir_nofollow(root)?;
        for seg in &components[..components.len() - 1] {
            dir = openat_dir_nofollow(&dir, seg)?;
        }
        openat_regular_file_nofollow(&dir, &components[components.len() - 1])
    }
    #[cfg(not(unix))]
    {
        open_regular_file_nofollow(path)
    }
}

/// Read a bounded regular file strictly contained under `root` without following symlinks or blocking on FIFOs.
pub fn read_contained_file_bounded(root: &Path, path: &Path, max_bytes: usize) -> Result<Vec<u8>> {
    let file = open_contained_regular_file(root, path)?;
    read_open_file_bounded(file, max_bytes)
}

/// Read a bounded UTF-8 regular file strictly contained under `root`.
pub fn read_contained_to_string_bounded(
    root: &Path,
    path: &Path,
    max_bytes: usize,
) -> Result<String> {
    let bytes = read_contained_file_bounded(root, path, max_bytes)?;
    String::from_utf8(bytes)
        .map_err(|e| BenchError::Io(io::Error::new(io::ErrorKind::InvalidData, e)))
}

/// Atomically write a JSON-serializable value to `path`.
pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    atomic_write_bytes(path, &bytes)
}

/// Validate `editable` / `export.allow` patterns (03-pack-interface.md §2.4).
pub fn validate_editable_patterns(patterns: &[String]) -> Result<()> {
    for pat in patterns {
        if pat.is_empty() {
            return Err(BenchError::InvalidPack(
                "editable pattern must not be empty".to_string(),
            ));
        }
        if pat.starts_with('/') || pat.starts_with('\\') {
            return Err(BenchError::InvalidPack(format!(
                "editable pattern must not be absolute: '{pat}'"
            )));
        }
        if pat.split('/').any(|seg| seg == "..") {
            return Err(BenchError::InvalidPack(format!(
                "editable pattern must not contain '..': '{pat}'"
            )));
        }
        for reserved in RESERVED_ROOT_NAMES {
            if glob_match(pat, reserved) {
                return Err(BenchError::InvalidPack(format!(
                    "editable pattern '{pat}' matches reserved root name '{reserved}'"
                )));
            }
        }
    }
    Ok(())
}

/// Returns true if `rel_path` is a safe relative path matching at least one pattern in `patterns`.
pub fn matches_editable_patterns(rel_path: &str, patterns: &[String]) -> bool {
    if rel_path.is_empty() || rel_path.starts_with('/') || rel_path.starts_with('\\') {
        return false;
    }
    let normalized = rel_path.replace('\\', "/");
    if normalized.split('/').any(|s| s == ".." || s.is_empty()) {
        return false;
    }
    if RESERVED_ROOT_NAMES
        .iter()
        .any(|r| normalized == *r || normalized.starts_with(&format!("{r}/")))
    {
        return false;
    }
    patterns.iter().any(|p| glob_match(p, &normalized))
}

/// Glob matcher supporting `*` (single segment), `?` (single char in segment), and `**` (cross-directory).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pat_segs: Vec<&str> = pattern.split('/').collect();
    let txt_segs: Vec<&str> = text.split('/').collect();
    glob_match_segments(&pat_segs, &txt_segs)
}

fn glob_match_segments(pat: &[&str], txt: &[&str]) -> bool {
    match (pat.first(), txt.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            // `**` matches zero or more path segments.
            glob_match_segments(&pat[1..], txt)
                || (!txt.is_empty() && glob_match_segments(pat, &txt[1..]))
        }
        (Some(_), None) | (None, Some(_)) => false,
        (Some(p), Some(t)) => segment_match(p, t) && glob_match_segments(&pat[1..], &txt[1..]),
    }
}

fn segment_match(pat: &str, txt: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = txt.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Returns true if an environment variable name is an API key variable (D30, 06-adapters.md §2.1).
pub fn is_api_key_var(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if upper.contains("API_KEY") || upper.contains("APIKEY") {
        return true;
    }
    EXPLICIT_API_KEY_VARS.iter().any(|v| *v == upper)
}

/// Verify that an environment map contains no API-key variables.
pub fn validate_no_api_keys(env: &BTreeMap<String, String>) -> Result<()> {
    for key in env.keys() {
        if is_api_key_var(key) {
            return Err(BenchError::EnvViolation(format!(
                "API-key variable '{key}' is forbidden in allow-listed environment"
            )));
        }
    }
    Ok(())
}

/// Default safe PATH for pack step execution.
pub fn default_safe_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string())
}

/// Build the strictly allow-listed environment for pack executables (03-pack-interface.md §4).
///
/// Nothing is inherited from the caller's process environment.
pub fn build_step_env(
    path_var: &str,
    scratch_dir: &Path,
    pack_dir: &Path,
    run_context: Option<(&str, u32, f64)>,
) -> Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), path_var.to_string());
    env.insert("LANG".to_string(), "C.UTF-8".to_string());
    env.insert("TZ".to_string(), "UTC".to_string());
    env.insert("HOME".to_string(), scratch_dir.display().to_string());
    env.insert("TMPDIR".to_string(), scratch_dir.display().to_string());
    env.insert("HX_PACK_DIR".to_string(), pack_dir.display().to_string());

    if let Some((job_id, trial_index, start_age_s)) = run_context {
        env.insert("HX_JOB_ID".to_string(), job_id.to_string());
        env.insert("HX_TRIAL_INDEX".to_string(), trial_index.to_string());
        env.insert("HX_START_AGE_S".to_string(), format!("{start_age_s}"));
    }

    validate_no_api_keys(&env)?;
    Ok(env)
}

/// Build the strictly allow-listed environment for a vendor tool leg (06-adapters.md §2.8, D30).
///
/// Only explicit allow-listed keys are copied from `source_env`, plus any safe `extra_vars`.
/// Any API-key variable in `source_env` is dropped; any API-key variable in `extra_vars` is an error.
pub fn build_leg_env(
    source_env: &BTreeMap<String, String>,
    extra_vars: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>> {
    const LEG_ALLOWLIST: &[&str] = &["PATH", "HOME", "USER", "LOGNAME", "LANG", "TERM", "TMPDIR"];
    let mut env = BTreeMap::new();
    for key in LEG_ALLOWLIST {
        if let Some(val) = source_env.get(*key) {
            env.insert((*key).to_string(), val.clone());
        }
    }
    for (k, v) in extra_vars {
        if is_api_key_var(k) {
            return Err(BenchError::EnvViolation(format!(
                "refused to add API-key variable '{k}' to leg environment"
            )));
        }
        env.insert(k.clone(), v.clone());
    }
    validate_no_api_keys(&env)?;
    Ok(env)
}

/// Compute the hash of the current executable binary (best-effort, falling back to version hash).
pub fn current_program_hash() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| hash_file(&p).ok())
        .unwrap_or_else(|| hash_bytes(env!("CARGO_PKG_VERSION").as_bytes()))
}

/// Check if a Unix process with `pid` is alive (without sending any terminating signal).
#[cfg(unix)]
pub fn is_process_alive(pid: u32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: POSIX kill(pid, 0) performs only existence/permission check and sends no signal.
    let rc = unsafe { kill(pid as i32, 0) };
    if rc == 0 {
        true
    } else {
        let err = io::Error::last_os_error();
        // EPERM means the process exists even though we cannot signal it.
        err.raw_os_error() == Some(1)
    }
}

#[cfg(not(unix))]
pub fn is_process_alive(_pid: u32) -> bool {
    false
}

/// Check if ANY process in Unix process group `pgid` is still alive (`kill(-pgid, 0)`).
#[cfg(unix)]
pub fn is_process_group_alive(pgid: u32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pgid == 0 || pgid > i32::MAX as u32 {
        return false;
    }
    let neg_pgid = -(pgid as i32);
    // SAFETY: POSIX kill(-pgid, 0) checks process-group existence without sending a signal.
    let rc = unsafe { kill(neg_pgid, 0) };
    if rc == 0 {
        true
    } else {
        let err = io::Error::last_os_error();
        err.raw_os_error() == Some(1)
    }
}

#[cfg(not(unix))]
pub fn is_process_group_alive(_pgid: u32) -> bool {
    false
}

/// Terminate ONLY our own process group (`pgid`) by sending SIGTERM, waiting briefly, then SIGKILL.
#[cfg(unix)]
pub fn terminate_own_process_group(pgid: u32, grace_ms: u64) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGTERM: i32 = 15;
    const SIGKILL: i32 = 9;
    if pgid == 0 || pgid > i32::MAX as u32 {
        return;
    }
    let neg_pgid = -(pgid as i32);
    // SAFETY: POSIX kill(-pgid, SIGTERM) terminates only our own spawned process group.
    unsafe {
        let _ = kill(neg_pgid, SIGTERM);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(grace_ms);
    while std::time::Instant::now() < deadline {
        if !is_process_group_alive(pgid) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // SAFETY: Escalate to SIGKILL on our own process group after grace window.
    unsafe {
        let _ = kill(neg_pgid, SIGKILL);
    }
}

#[cfg(not(unix))]
pub fn terminate_own_process_group(_pgid: u32, _grace_ms: u64) {}
