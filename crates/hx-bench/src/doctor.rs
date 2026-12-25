//! Offline `hx doctor` (D-01..D-25) and `hx attest` validation/tracking (M0-11, M5-18, M6-T10).
//!
//! Safety invariant (AGENTS.md, D30): `allow_live` defaults to `false`.
//! Offline doctor NEVER invokes real vendor plans or makes model calls.

use crate::common::{
    atomic_write_json, build_leg_env, is_api_key_var, validate_no_api_keys, BenchError, Result,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;

/// Supported vendor tools / providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Claude,
    Codex,
    Agy,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::Claude, Provider::Codex, Provider::Agy];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Provider {
    type Err = BenchError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "agy" => Ok(Self::Agy),
            other => Err(BenchError::InvalidAttestation(format!(
                "unknown provider '{other}': expected one of claude, codex, agy"
            ))),
        }
    }
}

/// Owner attestation subjects (`hx attest`, 02-data-model.md §5.2, 09-owner-controls.md §3 & §10.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttestSubject {
    PlanTier,
    AccountVerified,
    TrainingSwitch,
    Overflow,
    ApiCredits,
    Clearance,
    ActionTerms,
}

impl AttestSubject {
    pub const ALL: [AttestSubject; 7] = [
        AttestSubject::PlanTier,
        AttestSubject::AccountVerified,
        AttestSubject::TrainingSwitch,
        AttestSubject::Overflow,
        AttestSubject::ApiCredits,
        AttestSubject::Clearance,
        AttestSubject::ActionTerms,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PlanTier => "plan_tier",
            Self::AccountVerified => "account_verified",
            Self::TrainingSwitch => "training_switch",
            Self::Overflow => "overflow",
            Self::ApiCredits => "api_credits",
            Self::Clearance => "clearance",
            Self::ActionTerms => "action_terms",
        }
    }
}

impl fmt::Display for AttestSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AttestSubject {
    type Err = BenchError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "plan_tier" => Ok(Self::PlanTier),
            "account_verified" => Ok(Self::AccountVerified),
            "training_switch" => Ok(Self::TrainingSwitch),
            "overflow" => Ok(Self::Overflow),
            "api_credits" => Ok(Self::ApiCredits),
            "clearance" => Ok(Self::Clearance),
            "action_terms" => Ok(Self::ActionTerms),
            other => Err(BenchError::InvalidAttestation(format!(
                "unknown subject '{other}': expected one of plan_tier, account_verified, training_switch, overflow, api_credits, clearance, action_terms"
            ))),
        }
    }
}

/// Single recorded attestation (`attest.recorded` event shape, 02-data-model.md §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttestRecord {
    pub provider: Provider,
    pub subject: AttestSubject,
    pub value: String,
    #[serde(default)]
    pub note: Option<String>,
    pub recorded_at: DateTime<Utc>,
}

/// Validate an attestation's value and optional note.
///
/// Rejects invalid enum values, email addresses / account identifiers, and secret-like strings.
pub fn validate_attestation(
    provider: Provider,
    subject: AttestSubject,
    value: &str,
    note: Option<&str>,
) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(BenchError::InvalidAttestation(
            "attestation value must not be empty".to_string(),
        ));
    }
    reject_pii_or_secret(trimmed, "value")?;
    if let Some(n) = note {
        reject_pii_or_secret(n, "note")?;
    }

    let normalized = trimmed.to_ascii_lowercase();
    match subject {
        AttestSubject::PlanTier => {
            if trimmed.len() > 64 {
                return Err(BenchError::InvalidAttestation(
                    "plan_tier value is too long".to_string(),
                ));
            }
            Ok(trimmed.to_string())
        }
        AttestSubject::AccountVerified => match normalized.as_str() {
            "yes" | "true" => Ok("yes".to_string()),
            "no" | "false" => Ok("no".to_string()),
            _ => Err(BenchError::InvalidAttestation(format!(
                "account_verified for {provider} must be 'yes' or 'no', got '{trimmed}'"
            ))),
        },
        AttestSubject::TrainingSwitch => match normalized.as_str() {
            "off" | "on" => Ok(normalized),
            _ => Err(BenchError::InvalidAttestation(format!(
                "training_switch for {provider} must be 'off' or 'on', got '{trimmed}'"
            ))),
        },
        AttestSubject::Overflow => match normalized.as_str() {
            "off" | "on" => Ok(normalized),
            _ => Err(BenchError::InvalidAttestation(format!(
                "overflow for {provider} must be 'off' or 'on', got '{trimmed}'"
            ))),
        },
        AttestSubject::ApiCredits => match normalized.as_str() {
            "none" | "unclaimed" | "claimed" | "off" | "zero" => Ok(normalized),
            _ => Err(BenchError::InvalidAttestation(format!(
                "api_credits for {provider} must be one of none|unclaimed|claimed|off|zero, got '{trimmed}'"
            ))),
        },
        AttestSubject::Clearance => match normalized.as_str() {
            "open" | "private" => Ok(normalized),
            _ => Err(BenchError::InvalidAttestation(format!(
                "clearance for {provider} must be 'open' or 'private', got '{trimmed}'"
            ))),
        },
        AttestSubject::ActionTerms => {
            if trimmed.len() > 64 {
                return Err(BenchError::InvalidAttestation(
                    "action_terms value is too long".to_string(),
                ));
            }
            let valid_token = matches!(
                normalized.as_str(),
                "permitted" | "yes" | "true" | "attested" | "all" | "no" | "false" | "denied" | "manual"
            ) || normalized
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
            if !valid_token {
                return Err(BenchError::InvalidAttestation(format!(
                    "action_terms for {provider} must be permitted|yes|no|manual|attested or an action type name, got '{trimmed}'"
                )));
            }
            Ok(normalized)
        }
    }
}

fn reject_pii_or_secret(text: &str, field: &str) -> Result<()> {
    if text.contains('@') {
        return Err(BenchError::InvalidAttestation(format!(
            "attestation {field} must never contain an account email or handle"
        )));
    }
    let lower = text.to_ascii_lowercase();
    for marker in ["sk-ant-", "sk-proj-", "aiza", "api_key=", "bearer "] {
        if lower.contains(marker) {
            return Err(BenchError::InvalidAttestation(format!(
                "attestation {field} appears to contain a secret or credential"
            )));
        }
    }
    Ok(())
}

/// Store of owner attestations (in-memory or persisted to JSON).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AttestStore {
    /// Keyed by `(provider, subject)` as `"<provider>:<subject>"`.
    pub records: BTreeMap<String, AttestRecord>,
}

impl AttestStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::new());
        }
        let text = fs::read_to_string(path)?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        atomic_write_json(path, self)
    }

    /// Record a validated attestation stamped with `now`.
    pub fn record(
        &mut self,
        provider: Provider,
        subject: AttestSubject,
        value: &str,
        note: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<AttestRecord> {
        let normalized = validate_attestation(provider, subject, value, note.as_deref())?;
        let rec = AttestRecord {
            provider,
            subject,
            value: normalized,
            note,
            recorded_at: now,
        };
        let key = format!("{}:{}", provider.as_str(), subject.as_str());
        self.records.insert(key, rec.clone());
        Ok(rec)
    }

    /// Look up the latest attestation for `(provider, subject)`.
    pub fn get(&self, provider: Provider, subject: AttestSubject) -> Option<&AttestRecord> {
        let key = format!("{}:{}", provider.as_str(), subject.as_str());
        self.records.get(&key)
    }

    /// List all stored attestations in deterministic order.
    pub fn list(&self) -> Vec<&AttestRecord> {
        self.records.values().collect()
    }

    /// Format stored attestations with their age relative to `now` (for `hx attest`).
    pub fn format_table(&self, now: DateTime<Utc>) -> String {
        if self.records.is_empty() {
            return "No attestations recorded.\n".to_string();
        }
        let mut out =
            String::from("provider  subject           value      age        recorded_at\n");
        for rec in self.records.values() {
            let age = now - rec.recorded_at;
            let age_str = if age.num_days() > 0 {
                format!("{}d", age.num_days())
            } else if age.num_hours() > 0 {
                format!("{}h", age.num_hours())
            } else {
                format!("{}m", age.num_minutes().max(0))
            };
            out.push_str(&format!(
                "{:<9} {:<17} {:<10} {:<10} {}\n",
                rec.provider.as_str(),
                rec.subject.as_str(),
                rec.value,
                age_str,
                rec.recorded_at.to_rfc3339()
            ));
        }
        out
    }
}

/// Answer recorded for one doctor item and tool (`doctor.recorded`, M0.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorAnswer {
    Yes,
    No,
    Unknown,
}

impl DoctorAnswer {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Unknown => "unknown",
        }
    }
}

/// Who produced a doctor record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckedBy {
    Program,
    Owner,
}

/// Specification of one item in the D-01..D-25 registry (`open-questions.md` §3, M0/M5/M6).
#[derive(Debug, Clone, Copy)]
pub struct DoctorItemSpec {
    pub id: &'static str,
    pub tools: &'static [Provider],
    pub blocking_m1: bool,
    pub owner_attested: bool,
    pub summary: &'static str,
}

const ALL_TOOLS: &[Provider] = &[Provider::Claude, Provider::Codex, Provider::Agy];
const CLAUDE_ONLY: &[Provider] = &[Provider::Claude];
const CODEX_ONLY: &[Provider] = &[Provider::Codex];
const AGY_ONLY: &[Provider] = &[Provider::Agy];
const CODEX_AND_AGY: &[Provider] = &[Provider::Codex, Provider::Agy];

/// Authoritative D-01..D-25 item registry matching `docs/spec/open-questions.md` §3,
/// `docs/milestones/M0.md`, `docs/milestones/M5.md`, and `docs/milestones/M6.md`.
pub const DOCTOR_ITEMS: &[DoctorItemSpec] = &[
    DoctorItemSpec {
        id: "D-01",
        tools: ALL_TOOLS,
        blocking_m1: true,
        owner_attested: true,
        summary: "Plan tier per vendor; whether Claude account is verified (owner)",
    },
    DoctorItemSpec {
        id: "D-02",
        tools: ALL_TOOLS,
        blocking_m1: true,
        owner_attested: true,
        summary:
            "Training switches off; paid overflow off at all three; API credits status (owner)",
    },
    DoctorItemSpec {
        id: "D-03",
        tools: ALL_TOOLS,
        blocking_m1: true,
        owner_attested: false,
        summary: "Sign-in works and stays valid under the worker OS user",
    },
    DoctorItemSpec {
        id: "D-04",
        tools: ALL_TOOLS,
        blocking_m1: true,
        owner_attested: false,
        summary: "File drop works inside tool sandbox; sockets and git commits blocked",
    },
    DoctorItemSpec {
        id: "D-05",
        tools: ALL_TOOLS,
        blocking_m1: true,
        owner_attested: false,
        summary: "Permission settings let a leg build and test in its clone without prompts",
    },
    DoctorItemSpec {
        id: "D-06",
        tools: CLAUDE_ONLY,
        blocking_m1: true,
        owner_attested: false,
        summary: "Whether rate_limit_event / status-line limits / headless usage can be read",
    },
    DoctorItemSpec {
        id: "D-07",
        tools: CLAUDE_ONLY,
        blocking_m1: true,
        owner_attested: false,
        summary: "Whether a run failing at the watchdog cap carries the structured reset time",
    },
    DoctorItemSpec {
        id: "D-08",
        tools: CODEX_AND_AGY,
        blocking_m1: true,
        owner_attested: false,
        summary: "Whether codex exec --json carries rate-limit fields; exit codes at a plan limit",
    },
    DoctorItemSpec {
        id: "D-09",
        tools: CODEX_ONLY,
        blocking_m1: true,
        owner_attested: false,
        summary:
            "Whether one codex app-server holds several threads with separate cwd and sandboxes",
    },
    DoctorItemSpec {
        id: "D-10",
        tools: AGY_ONLY,
        blocking_m1: true,
        owner_attested: false,
        summary: "Shape of agy usage --json on the paid plan",
    },
    DoctorItemSpec {
        id: "D-11",
        tools: AGY_ONLY,
        blocking_m1: true,
        owner_attested: false,
        summary: "Whether two concurrent agy processes stay apart with and without --no-server",
    },
    DoctorItemSpec {
        id: "D-12",
        tools: CODEX_AND_AGY,
        blocking_m1: true,
        owner_attested: false,
        summary: "Setting that caps subagents",
    },
    DoctorItemSpec {
        id: "D-13",
        tools: ALL_TOOLS,
        blocking_m1: true,
        owner_attested: false,
        summary: "How web search is switched off",
    },
    DoctorItemSpec {
        id: "D-14",
        tools: ALL_TOOLS,
        blocking_m1: false,
        owner_attested: false,
        summary: "Real concurrency ceiling per provider (M2; does not block M1)",
    },
    DoctorItemSpec {
        id: "D-15",
        tools: ALL_TOOLS,
        blocking_m1: true,
        owner_attested: false,
        summary: "Schema-valid result returned",
    },
    DoctorItemSpec {
        id: "D-16",
        tools: ALL_TOOLS,
        blocking_m1: true,
        owner_attested: false,
        summary: "Used fraction in [0, 1] and future reset time read for every window",
    },
    DoctorItemSpec {
        id: "D-17",
        tools: ALL_TOOLS,
        blocking_m1: true,
        owner_attested: false,
        summary: "Denied tool call is detected",
    },
    DoctorItemSpec {
        id: "D-18",
        tools: ALL_TOOLS,
        blocking_m1: true,
        owner_attested: false,
        summary: "No API-key variable present in the environment a leg would get",
    },
    // M5 items (docs/spec/open-questions.md §3, docs/milestones/M5.md — never block M1)
    DoctorItemSpec {
        id: "D-19",
        tools: ALL_TOOLS,
        blocking_m1: false,
        owner_attested: false,
        summary: "No memory is kept between sessions under the worker user, or it can be switched off (M5, D48)",
    },
    DoctorItemSpec {
        id: "D-20",
        tools: ALL_TOOLS,
        blocking_m1: false,
        owner_attested: false,
        summary: "Grading session returns a schema-valid answer and writes nothing else (M5, D51)",
    },
    DoctorItemSpec {
        id: "D-21",
        tools: ALL_TOOLS,
        blocking_m1: false,
        owner_attested: false,
        summary: "Tool reports an exact model version and whether it can be pinned (M5, D47)",
    },
    DoctorItemSpec {
        id: "D-22",
        tools: ALL_TOOLS,
        blocking_m1: false,
        owner_attested: false,
        summary: "Sign-in works under a second worker user (M5, D48)",
    },
    DoctorItemSpec {
        id: "D-23",
        tools: ALL_TOOLS,
        blocking_m1: false,
        owner_attested: false,
        summary: "Text addressed to the grader inside an entry is not obeyed (M5, D51)",
    },
    DoctorItemSpec {
        id: "D-24",
        tools: ALL_TOOLS,
        blocking_m1: false,
        owner_attested: true,
        summary: "Platform current terms in pack and attested for each interface action type; observe credential read-only (M5, D54, owner)",
    },
    // M6 item (docs/spec/open-questions.md §3, docs/milestones/M6.md — never blocks M0..M5)
    DoctorItemSpec {
        id: "D-25",
        tools: ALL_TOOLS,
        blocking_m1: false,
        owner_attested: false,
        summary: "Interactive session resume works for hx leg debrief without carrying memory into fresh worker legs (M6, D63)",
    },
];

/// Single doctor check output (`doctor.recorded` event payload, 02-data-model.md §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorRecord {
    pub item: String,
    pub tool: Provider,
    pub tool_version: Option<String>,
    pub answer: DoctorAnswer,
    pub value: Option<String>,
    pub evidence: Option<String>,
    pub checked_by: CheckedBy,
    pub blocking: bool,
    pub recorded_at: DateTime<Utc>,
}

/// Configuration for running `hx doctor`.
#[derive(Debug, Clone)]
pub struct DoctorConfig {
    /// MUST remain `false` by default (AGENTS.md): never run live vendor plans unattended.
    pub allow_live: bool,
    /// Optional explicit binary paths per provider (overrides PATH lookup).
    pub tool_bins: BTreeMap<Provider, PathBuf>,
    /// Directories to search for tool binaries when `tool_bins` has no entry.
    /// Empty list simulates all tools missing deterministically.
    pub search_paths: Vec<PathBuf>,
    /// Simulated host environment to test D-18 allow-list stripping.
    pub host_env: BTreeMap<String, String>,
    /// Extra per-tool environment variables to include in leg env construction.
    pub extra_leg_env: BTreeMap<String, String>,
    /// Optional filter to a single provider (`--tool`).
    pub filter_tool: Option<Provider>,
    /// Optional filter to a single item (`--item D-NN`).
    pub filter_item: Option<String>,
}

impl Default for DoctorConfig {
    fn default() -> Self {
        let search_paths = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        let host_env: BTreeMap<String, String> = std::env::vars().collect();
        Self {
            allow_live: false,
            tool_bins: BTreeMap::new(),
            search_paths,
            host_env,
            extra_leg_env: BTreeMap::new(),
            filter_tool: None,
            filter_item: None,
        }
    }
}

/// Result of running `hx doctor`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub allow_live: bool,
    pub model_calls_made: u32,
    pub exit_code: i32,
    pub tool_versions: BTreeMap<Provider, Option<String>>,
    pub records: Vec<DoctorRecord>,
}

/// Discovered binary information for a tool.
#[derive(Debug, Clone)]
struct DiscoveredTool {
    path: Option<PathBuf>,
    version: Option<String>,
}

/// Verify D-18 directly on a constructed leg environment.
///
/// Builds the leg environment via the strict allow-list, checks that all API-key variables
/// from `host_env` were stripped, and checks that no forbidden key entered via `extra_vars`.
pub fn check_d18_leg_env(
    host_env: &BTreeMap<String, String>,
    extra_vars: &BTreeMap<String, String>,
) -> std::result::Result<(BTreeMap<String, String>, Vec<String>), String> {
    let stripped_from_host: Vec<String> = host_env
        .keys()
        .filter(|k| is_api_key_var(k))
        .cloned()
        .collect();

    let built = build_leg_env(host_env, extra_vars).map_err(|e| e.to_string())?;
    validate_no_api_keys(&built).map_err(|e| e.to_string())?;
    Ok((built, stripped_from_host))
}

/// Run `hx doctor` over D-01..D-25.
///
/// With `cfg.allow_live == false` (the default), makes ZERO model calls and NEVER touches
/// live vendor plans. When tools are missing, reports every item cleanly as `unknown` with
/// a reason and exits with code 1 if any M1-blocking item is `no` or `unknown`.
pub fn run_doctor(cfg: &DoctorConfig, attestations: &AttestStore) -> DoctorReport {
    let now = Utc::now();
    let mut discovered: BTreeMap<Provider, DiscoveredTool> = BTreeMap::new();
    let mut tool_versions: BTreeMap<Provider, Option<String>> = BTreeMap::new();

    for provider in Provider::ALL {
        let info = discover_tool(provider, cfg);
        tool_versions.insert(provider, info.version.clone());
        discovered.insert(provider, info);
    }

    let mut records = Vec::new();
    for spec in DOCTOR_ITEMS {
        if let Some(ref wanted_item) = cfg.filter_item {
            if wanted_item != spec.id {
                continue;
            }
        }
        for &tool in spec.tools {
            if let Some(wanted_tool) = cfg.filter_tool {
                if wanted_tool != tool {
                    continue;
                }
            }
            let disc = &discovered[&tool];
            let rec = evaluate_item(spec, tool, disc, cfg, attestations, now);
            records.push(rec);
        }
    }

    let has_blocking_failure = records
        .iter()
        .any(|r| r.blocking && matches!(r.answer, DoctorAnswer::No | DoctorAnswer::Unknown));

    DoctorReport {
        allow_live: cfg.allow_live,
        // Offline doctor never invokes any model; live mode is explicitly gated and unimplemented here.
        model_calls_made: 0,
        exit_code: if has_blocking_failure { 1 } else { 0 },
        tool_versions,
        records,
    }
}

fn evaluate_item(
    spec: &DoctorItemSpec,
    tool: Provider,
    disc: &DiscoveredTool,
    cfg: &DoctorConfig,
    attestations: &AttestStore,
    now: DateTime<Utc>,
) -> DoctorRecord {
    match spec.id {
        "D-01" => evaluate_d01(spec, tool, disc, attestations, now),
        "D-02" => evaluate_d02(spec, tool, disc, attestations, now),
        "D-14" => DoctorRecord {
            item: spec.id.to_string(),
            tool,
            tool_version: disc.version.clone(),
            answer: DoctorAnswer::Unknown,
            value: Some("requires multi-day real legs (M2); does not block M1".to_string()),
            evidence: None,
            checked_by: CheckedBy::Program,
            blocking: spec.blocking_m1,
            recorded_at: now,
        },
        "D-18" => evaluate_d18(spec, tool, disc, cfg, now),
        "D-19" | "D-20" | "D-21" | "D-22" | "D-23" => {
            evaluate_m5_tool_item(spec, tool, disc, cfg, now)
        }
        "D-24" => evaluate_d24(spec, tool, disc, attestations, now),
        "D-25" => evaluate_d25(spec, tool, disc, cfg, now),
        _ => {
            let reason = if disc.path.is_none() {
                format!("tool binary '{}' not found", tool.as_str())
            } else if !cfg.allow_live {
                "offline mode (allow_live=false): live vendor probe requires owner consent"
                    .to_string()
            } else {
                "live probe not implemented in offline doctor; verify manually with owner present"
                    .to_string()
            };
            DoctorRecord {
                item: spec.id.to_string(),
                tool,
                tool_version: disc.version.clone(),
                answer: DoctorAnswer::Unknown,
                value: Some(reason),
                evidence: None,
                checked_by: CheckedBy::Program,
                blocking: spec.blocking_m1,
                recorded_at: now,
            }
        }
    }
}

fn evaluate_d01(
    spec: &DoctorItemSpec,
    tool: Provider,
    disc: &DiscoveredTool,
    attestations: &AttestStore,
    now: DateTime<Utc>,
) -> DoctorRecord {
    let tier = attestations.get(tool, AttestSubject::PlanTier);
    let verified = attestations.get(tool, AttestSubject::AccountVerified);

    let (answer, value) = match tool {
        Provider::Claude => match (tier, verified) {
            (Some(t), Some(v)) if v.value == "yes" => (
                DoctorAnswer::Yes,
                format!("plan_tier={}, account_verified=yes", t.value),
            ),
            (Some(t), Some(v)) => (
                DoctorAnswer::No,
                format!("plan_tier={}, account_verified={}", t.value, v.value),
            ),
            (None, None) => (
                DoctorAnswer::Unknown,
                "missing owner attestations: plan_tier and account_verified (run hx attest)"
                    .to_string(),
            ),
            (None, Some(_)) => (
                DoctorAnswer::Unknown,
                "missing owner attestation: plan_tier (run hx attest claude plan_tier <tier>)"
                    .to_string(),
            ),
            (Some(_), None) => (
                DoctorAnswer::Unknown,
                "missing owner attestation: account_verified (run hx attest claude account_verified yes|no)"
                    .to_string(),
            ),
        },
        Provider::Codex | Provider::Agy => match tier {
            Some(t) => (DoctorAnswer::Yes, format!("plan_tier={}", t.value)),
            None => (
                DoctorAnswer::Unknown,
                format!(
                    "missing owner attestation: plan_tier (run hx attest {} plan_tier <tier>)",
                    tool.as_str()
                ),
            ),
        },
    };

    DoctorRecord {
        item: spec.id.to_string(),
        tool,
        tool_version: disc.version.clone(),
        answer,
        value: Some(value),
        evidence: None,
        checked_by: CheckedBy::Owner,
        blocking: spec.blocking_m1,
        recorded_at: now,
    }
}

fn evaluate_d02(
    spec: &DoctorItemSpec,
    tool: Provider,
    disc: &DiscoveredTool,
    attestations: &AttestStore,
    now: DateTime<Utc>,
) -> DoctorRecord {
    let training = attestations.get(tool, AttestSubject::TrainingSwitch);
    let overflow = attestations.get(tool, AttestSubject::Overflow);
    let credits = attestations.get(tool, AttestSubject::ApiCredits);

    let (answer, value) = match (training, overflow) {
        (Some(tr), Some(ov)) => {
            let credits_val = credits.map(|c| c.value.as_str());
            let credits_txt = credits_val.unwrap_or("unrecorded");
            let credits_safe = matches!(credits_val, Some("none" | "unclaimed" | "off" | "zero"));
            if tr.value != "off" || ov.value != "off" {
                (
                    DoctorAnswer::No,
                    format!(
                        "training_switch={}, overflow={}, api_credits={credits_txt} (both switches must be off)",
                        tr.value, ov.value
                    ),
                )
            } else if credits_val == Some("claimed") {
                (
                    DoctorAnswer::No,
                    "training_switch=off, overflow=off, api_credits=claimed (API credits must not be claimed on flat-rate plan)".to_string(),
                )
            } else if credits_safe {
                (
                    DoctorAnswer::Yes,
                    format!("training_switch=off, overflow=off, api_credits={credits_txt}"),
                )
            } else {
                (
                    DoctorAnswer::Unknown,
                    format!(
                        "missing owner attestation: api_credits for {} (training_switch=off, overflow=off)",
                        tool.as_str()
                    ),
                )
            }
        }
        (None, None) => (
            DoctorAnswer::Unknown,
            format!(
                "missing owner attestations: training_switch and overflow for {}",
                tool.as_str()
            ),
        ),
        (None, Some(ov)) => (
            DoctorAnswer::Unknown,
            format!(
                "missing owner attestation: training_switch (overflow={})",
                ov.value
            ),
        ),
        (Some(tr), None) => (
            DoctorAnswer::Unknown,
            format!(
                "missing owner attestation: overflow (training_switch={})",
                tr.value
            ),
        ),
    };

    DoctorRecord {
        item: spec.id.to_string(),
        tool,
        tool_version: disc.version.clone(),
        answer,
        value: Some(value),
        evidence: None,
        checked_by: CheckedBy::Owner,
        blocking: spec.blocking_m1,
        recorded_at: now,
    }
}

fn evaluate_d18(
    spec: &DoctorItemSpec,
    tool: Provider,
    disc: &DiscoveredTool,
    cfg: &DoctorConfig,
    now: DateTime<Utc>,
) -> DoctorRecord {
    match check_d18_leg_env(&cfg.host_env, &cfg.extra_leg_env) {
        Err(violation) => DoctorRecord {
            item: spec.id.to_string(),
            tool,
            tool_version: disc.version.clone(),
            answer: DoctorAnswer::No,
            value: Some(violation),
            evidence: None,
            checked_by: CheckedBy::Program,
            blocking: spec.blocking_m1,
            recorded_at: now,
        },
        Ok((_env, stripped)) => {
            if disc.path.is_none() {
                DoctorRecord {
                    item: spec.id.to_string(),
                    tool,
                    tool_version: None,
                    answer: DoctorAnswer::Unknown,
                    value: Some(format!(
                        "tool binary '{}' not found (env allow-list verified clean; stripped {} host API-key vars)",
                        tool.as_str(),
                        stripped.len()
                    )),
                    evidence: None,
                    checked_by: CheckedBy::Program,
                    blocking: spec.blocking_m1,
                    recorded_at: now,
                }
            } else {
                DoctorRecord {
                    item: spec.id.to_string(),
                    tool,
                    tool_version: disc.version.clone(),
                    answer: DoctorAnswer::Yes,
                    value: Some(format!(
                        "allow-listed leg env contains 0 API-key vars (stripped {} from host env)",
                        stripped.len()
                    )),
                    evidence: None,
                    checked_by: CheckedBy::Program,
                    blocking: spec.blocking_m1,
                    recorded_at: now,
                }
            }
        }
    }
}

fn evaluate_m5_tool_item(
    spec: &DoctorItemSpec,
    tool: Provider,
    disc: &DiscoveredTool,
    cfg: &DoctorConfig,
    now: DateTime<Utc>,
) -> DoctorRecord {
    let reason = if disc.path.is_none() {
        format!(
            "tool binary '{}' not found (M5 item {}; does not block M1)",
            tool.as_str(),
            spec.id
        )
    } else if !cfg.allow_live {
        if spec.id == "D-21" {
            let ver = disc.version.as_deref().unwrap_or("unreported");
            format!(
                "offline mode (allow_live=false): binary reports '{ver}', exact model version pinning requires owner-consented live probe (does not block M1)"
            )
        } else {
            format!(
                "offline mode (allow_live=false): M5 probe {} requires owner consent (does not block M1)",
                spec.id
            )
        }
    } else {
        format!(
            "live M5 probe {} not implemented in offline doctor; verify manually with owner present",
            spec.id
        )
    };

    DoctorRecord {
        item: spec.id.to_string(),
        tool,
        tool_version: disc.version.clone(),
        answer: DoctorAnswer::Unknown,
        value: Some(reason),
        evidence: None,
        checked_by: CheckedBy::Program,
        blocking: spec.blocking_m1,
        recorded_at: now,
    }
}

fn evaluate_d24(
    spec: &DoctorItemSpec,
    tool: Provider,
    disc: &DiscoveredTool,
    attestations: &AttestStore,
    now: DateTime<Utc>,
) -> DoctorRecord {
    let att = attestations.get(tool, AttestSubject::ActionTerms);
    let (answer, value) = match att {
        Some(rec) => match rec.value.as_str() {
            "no" | "false" | "denied" | "manual" => (
                DoctorAnswer::No,
                format!(
                    "action_terms={} (mode stays manual; does not block M1)",
                    rec.value
                ),
            ),
            _ => (
                DoctorAnswer::Yes,
                format!(
                    "action_terms={} (interface action terms attested by owner)",
                    rec.value
                ),
            ),
        },
        None => (
            DoctorAnswer::Unknown,
            format!(
                "missing owner attestation: action_terms for {} (mode stays manual; does not block M1)",
                tool.as_str()
            ),
        ),
    };

    DoctorRecord {
        item: spec.id.to_string(),
        tool,
        tool_version: disc.version.clone(),
        answer,
        value: Some(value),
        evidence: None,
        checked_by: CheckedBy::Owner,
        blocking: spec.blocking_m1,
        recorded_at: now,
    }
}

fn evaluate_d25(
    spec: &DoctorItemSpec,
    tool: Provider,
    disc: &DiscoveredTool,
    cfg: &DoctorConfig,
    now: DateTime<Utc>,
) -> DoctorRecord {
    let reason = if disc.path.is_none() {
        format!(
            "tool binary '{}' not found; hx leg debrief will use read-only fallback session (does not block M0..M5)",
            tool.as_str()
        )
    } else if !cfg.allow_live {
        "offline mode (allow_live=false): interactive debrief resume probe requires owner consent; hx leg debrief uses read-only fallback session".to_string()
    } else {
        "live interactive debrief resume probe not implemented in offline doctor; hx leg debrief uses read-only fallback session".to_string()
    };

    DoctorRecord {
        item: spec.id.to_string(),
        tool,
        tool_version: disc.version.clone(),
        answer: DoctorAnswer::Unknown,
        value: Some(reason),
        evidence: None,
        checked_by: CheckedBy::Program,
        blocking: spec.blocking_m1,
        recorded_at: now,
    }
}

fn discover_tool(provider: Provider, cfg: &DoctorConfig) -> DiscoveredTool {
    let candidate = if let Some(explicit) = cfg.tool_bins.get(&provider) {
        if is_executable_file(explicit) {
            Some(explicit.clone())
        } else {
            None
        }
    } else {
        let name = provider.as_str();
        cfg.search_paths
            .iter()
            .map(|dir| dir.join(name))
            .find(|p| is_executable_file(p))
    };

    let Some(path) = candidate else {
        return DiscoveredTool {
            path: None,
            version: None,
        };
    };

    // Calling `--version` only reads the binary's local version string; never calls any vendor plan.
    let version = probe_binary_version(&path);
    DiscoveredTool {
        path: Some(path),
        version,
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn probe_binary_version(bin: &Path) -> Option<String> {
    use std::io::Read;
    use std::time::{Duration, Instant};

    let mut cmd = Command::new(bin);
    cmd.arg("--version")
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().ok()?;
    let pid = child.id();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_thread = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(out) = stdout_pipe {
            let _ = out.take(8192).read_to_end(&mut buf);
        }
        buf
    });
    let stderr_thread = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(err) = stderr_pipe {
            let _ = err.take(8192).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    crate::common::terminate_own_process_group(pid, 200);
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                crate::common::terminate_own_process_group(pid, 200);
                let _ = child.wait();
                return None;
            }
        }
    }

    let stdout_bytes = stdout_thread.join().unwrap_or_default();
    let stderr_bytes = stderr_thread.join().unwrap_or_default();
    if timed_out {
        return None;
    }

    let text = if !stdout_bytes.is_empty() {
        String::from_utf8_lossy(&stdout_bytes).into_owned()
    } else {
        String::from_utf8_lossy(&stderr_bytes).into_owned()
    };
    let first_line = text.lines().next()?.trim();
    if first_line.is_empty() {
        None
    } else {
        Some(first_line.to_string())
    }
}

/// Format a `DoctorReport` as plain text (one line per item and tool, 09-owner-controls.md).
pub fn format_doctor_report(report: &DoctorReport) -> String {
    let mut out = String::new();
    for rec in &report.records {
        let ver = rec.tool_version.as_deref().unwrap_or("-");
        let val = rec.value.as_deref().unwrap_or("");
        out.push_str(&format!(
            "{}  {:<6}  {:<7}  {:<16}  {}\n",
            rec.item,
            rec.tool.as_str(),
            rec.answer.as_str(),
            ver,
            val
        ));
    }
    out
}

/// Persist every record of a `DoctorReport` into `hx_core::Ledger` as `doctor.recorded` events.
pub fn record_doctor_report_to_ledger(
    ledger: &mut hx_core::Ledger,
    report: &DoctorReport,
) -> Result<()> {
    for rec in &report.records {
        let checked_by = match rec.checked_by {
            CheckedBy::Program => "program",
            CheckedBy::Owner => "owner",
        };
        let mut payload = serde_json::json!({
            "item": rec.item,
            "tool": rec.tool.as_str(),
            "answer": rec.answer.as_str(),
            "checked_by": checked_by,
        });
        if let Some(obj) = payload.as_object_mut() {
            if let Some(ref ver) = rec.tool_version {
                obj.insert("tool_version".to_string(), serde_json::json!(ver));
            }
            if let Some(ref val) = rec.value {
                obj.insert("value".to_string(), serde_json::json!(val));
            }
            if let Some(ref ev) = rec.evidence {
                obj.insert("evidence".to_string(), serde_json::json!(ev));
            }
        }
        ledger.append("doctor.recorded", "supervisor", payload)?;
    }
    Ok(())
}

/// Persist a validated owner attestation to `hx_core::Ledger` as an `attest.recorded` event.
pub fn record_attest_to_ledger(
    ledger: &mut hx_core::Ledger,
    provider: Provider,
    subject: AttestSubject,
    value: &str,
    note: Option<&str>,
) -> Result<AttestRecord> {
    let normalized = validate_attestation(provider, subject, value, note)?;
    let mut payload = serde_json::json!({
        "provider": provider.as_str(),
        "subject": subject.as_str(),
        "value": normalized,
    });
    if let Some(n) = note {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("note".to_string(), serde_json::json!(n));
        }
    }
    let ev = ledger.append("attest.recorded", "owner", payload)?;
    let recorded_at = chrono::DateTime::parse_from_rfc3339(&ev.ts)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    Ok(AttestRecord {
        provider,
        subject,
        value: normalized,
        note: note.map(ToString::to_string),
        recorded_at,
    })
}

/// Load all owner attestations recorded in `hx_core::Ledger` into an `AttestStore`.
pub fn load_attest_store_from_ledger(ledger: &hx_core::Ledger) -> Result<AttestStore> {
    let mut store = AttestStore::new();
    for (_key, val, since) in ledger.list_attestations()? {
        let Some(provider_str) = val.get("provider").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(subject_str) = val.get("subject").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(value_str) = val.get("value").and_then(|v| v.as_str()) else {
            continue;
        };
        let Ok(provider) = Provider::from_str(provider_str) else {
            continue;
        };
        let Ok(subject) = AttestSubject::from_str(subject_str) else {
            continue;
        };
        let note = val
            .get("note")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let recorded_at = chrono::DateTime::parse_from_rfc3339(&since)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        let rec = AttestRecord {
            provider,
            subject,
            value: value_str.to_string(),
            note,
            recorded_at,
        };
        store
            .records
            .insert(format!("{}:{}", provider.as_str(), subject.as_str()), rec);
    }
    Ok(store)
}
