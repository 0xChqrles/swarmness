//! Direct owner 1-on-1 leg debriefs (`hx leg debrief <leg>`, D63, M6-03, M6-T07).
//!
//! Safety & isolation invariants (`docs/spec/12-strategist-and-owner-loop.md` §7.2 & §8.1):
//! - Refuses currently `running` or `starting` legs immediately (`leg_running`) so the owner never
//!   distorts an in-flight timed run or allowance.
//! - Verifies provider clearance for the leg's privacy class; forces web search and vendor
//!   feedback/rating OFF on `private`/`sealed` legs (D-13, D36, D64).
//! - Resumes interactively (`mode = "resume"`) ONLY when the leg has a resumable session ID,
//!   D-25 has not disallowed resume for the provider, and the provider runner supports resume;
//!   otherwise falls back cleanly (`mode = "fallback"`) to a fresh read-only interactive session
//!   seeded with `brief.md`, last snapshot diff, `result.json`, and verdicts.
//! - `./ask measure` and `./ask done` are unconditionally disabled during debrief.
//! - Snapshot directory is mounted read-only during the session.
//! - Transcript is stored ONLY under `$HX_HOME/legs/<leg-id>/debrief/<id>.jsonl` (`0o444`
//!   read-only audit file + content-addressed blob for `ledger.verify()` integrity) and recorded
//!   via `debrief.recorded` (`by: "runner"`).
//! - NEVER writes any claim, NEVER modifies any verdict or leg state, and is guaranteed invisible
//!   to successor briefs, `facts`, `runs`, strategist snapshots, and worker clones.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use hx_core::{compute_vendor_clearance, sha256_hex, Ledger, PrivacyClass, RecordClass};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::common::{default_safe_path, is_valid_git_hex_sha, BenchError, Result};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Interactive debrief execution mode (`docs/spec/12-strategist-and-owner-loop.md` §7.2 & §11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DebriefMode {
    Resume,
    Fallback,
}

impl DebriefMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resume => "resume",
            Self::Fallback => "fallback",
        }
    }
}

/// One owner message sent during an interactive 1-on-1 debrief.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebriefTurn {
    pub prompt: String,
    /// Optional simulated or measured duration of this turn in minutes.
    #[serde(default)]
    pub duration_minutes: Option<f64>,
}

impl DebriefTurn {
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            duration_minutes: None,
        }
    }

    pub fn with_minutes(prompt: impl Into<String>, minutes: f64) -> Self {
        Self {
            prompt: prompt.into(),
            duration_minutes: Some(minutes.max(0.0)),
        }
    }
}

/// Summary of one verdict belonging to the debriefed leg (non-exploit series only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebriefVerdictSummary {
    pub id: String,
    pub series: String,
    pub outcome: String,
    pub mean: f64,
    pub se: f64,
    pub jobs_used: i64,
    pub origin: String,
    pub rung: Option<String>,
    pub at: String,
}

/// Read-only seed context supplied when `hx leg debrief` runs in `fallback` mode (or inspected
/// alongside the read-only snapshot directory).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebriefFallbackSeed {
    pub brief_md: String,
    pub snapshot_diff: String,
    pub result_json: Option<Value>,
    pub verdicts: Vec<DebriefVerdictSummary>,
}

/// Complete launch specification passed to a [`DebriefProviderRunner`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebriefLaunchContext {
    pub debrief_id: String,
    pub leg_id: String,
    pub provider: String,
    pub family: String,
    pub model: String,
    pub leg_class: String,
    pub mode: DebriefMode,
    /// Resumable tool session ID when `mode == DebriefMode::Resume`.
    pub resume_session_id: Option<String>,
    /// Read-only snapshot directory holding `brief.md`, `diff.patch`, `result.json`, `verdicts.json`.
    pub snapshot_dir: PathBuf,
    /// File-drop verbs unconditionally disabled during debrief (`measure`, `done`).
    pub disabled_ask_verbs: Vec<String>,
    /// Read-only snapshot access flag (always `true`).
    pub read_only_snapshot: bool,
    /// Web search disabled flag (`true` on `private` / `sealed` legs, D-13/D64).
    pub web_search_disabled: bool,
    /// Vendor feedback/rating disabled flag (`true` on `private` / `sealed` legs, D36/D64).
    pub vendor_feedback_disabled: bool,
    /// Fallback seed payload (always populated for `Fallback`, `None` for `Resume`).
    pub fallback_seed: Option<DebriefFallbackSeed>,
}

/// Output returned by [`DebriefProviderRunner::run_debrief_session`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebriefSessionOutput {
    pub responses: Vec<String>,
    /// Optional provider quota delta counted as owner-initiated usage (outside `strategist_share`).
    #[serde(default)]
    pub quota_delta: Option<f64>,
    /// Optional total duration in minutes for `hx status` reporting.
    #[serde(default)]
    pub duration_minutes: Option<f64>,
}

/// One line in `$HX_HOME/legs/<leg-id>/debrief/<id>.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebriefTranscriptLine {
    pub turn: usize,
    pub role: String,
    pub content: String,
    pub at: String,
}

/// Result returned by [`run_leg_debrief`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebriefResult {
    pub debrief_id: String,
    pub leg_id: String,
    pub mode: DebriefMode,
    pub provider: String,
    pub transcript_path: PathBuf,
    pub transcript_hash: String,
    pub event_seq: u64,
    pub launch_context: DebriefLaunchContext,
    pub turns: Vec<DebriefTranscriptLine>,
    pub duration_minutes: f64,
    pub quota_delta: Option<f64>,
}

/// Provider-side interactive debrief runner interface (implemented by adapters or offline stubs).
pub trait DebriefProviderRunner {
    /// Returns whether the installed tool supports interactive session resume (D-25).
    fn supports_resume(&self, provider: &str) -> bool;

    /// Runs the interactive debrief turns against the leg in read-only mode.
    fn run_debrief_session(
        &self,
        ctx: &DebriefLaunchContext,
        owner_turns: &[DebriefTurn],
    ) -> Result<DebriefSessionOutput>;
}

/// Deterministic offline stub runner for M6-T07 tests (zero real model calls).
#[derive(Debug, Default)]
pub struct StubDebriefRunner {
    resume_supported: BTreeSet<String>,
    reply_prefix: String,
    recorded_launches: Mutex<Vec<DebriefLaunchContext>>,
    default_minutes_per_turn: f64,
}

impl StubDebriefRunner {
    pub fn new(resume_supported_providers: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            resume_supported: resume_supported_providers
                .into_iter()
                .map(Into::into)
                .collect(),
            reply_prefix: "leg-reply".to_string(),
            recorded_launches: Mutex::new(Vec::new()),
            default_minutes_per_turn: 1.5,
        }
    }

    pub fn with_reply_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.reply_prefix = prefix.into();
        self
    }

    pub fn recorded_launches(&self) -> Vec<DebriefLaunchContext> {
        self.recorded_launches
            .lock()
            .expect("lock recorded_launches")
            .clone()
    }
}

impl DebriefProviderRunner for StubDebriefRunner {
    fn supports_resume(&self, provider: &str) -> bool {
        self.resume_supported.contains(provider)
    }

    fn run_debrief_session(
        &self,
        ctx: &DebriefLaunchContext,
        owner_turns: &[DebriefTurn],
    ) -> Result<DebriefSessionOutput> {
        self.recorded_launches
            .lock()
            .expect("lock recorded_launches")
            .push(ctx.clone());

        let mut responses = Vec::with_capacity(owner_turns.len());
        let mut total_mins = 0.0f64;
        for (idx, turn) in owner_turns.iter().enumerate() {
            total_mins += turn
                .duration_minutes
                .unwrap_or(self.default_minutes_per_turn);
            let mode_tag = ctx.mode.as_str();
            let seed_info = match &ctx.fallback_seed {
                Some(seed) => format!(
                    " (seeded: brief={}B, verdicts={})",
                    seed.brief_md.len(),
                    seed.verdicts.len()
                ),
                None => String::new(),
            };
            responses.push(format!(
                "{} [{} mode={}{seed_info}] turn {}: acknowledged",
                self.reply_prefix,
                ctx.leg_id,
                mode_tag,
                idx + 1
            ));
        }

        Ok(DebriefSessionOutput {
            responses,
            quota_delta: Some(0.001 * owner_turns.len().max(1) as f64),
            duration_minutes: Some(total_mins),
        })
    }
}

struct LegRow {
    purpose: String,
    question: Option<String>,
    family: String,
    provider: String,
    model: String,
    base_commit: String,
    brief_hash: String,
    session: Option<String>,
    state: String,
    commit_hash: Option<String>,
    result_hash: Option<String>,
}

/// Runs a direct 1-on-1 owner debrief with `leg_id` (`hx leg debrief <leg>`, M6-03, M6-T07).
///
/// Enforces:
/// 1. Refuses `running` or `starting` legs immediately (`leg_running`).
/// 2. Checks provider clearance for the leg's privacy class (`class`), disabling web search and
///    vendor feedback/rating on `private` / `sealed` legs.
/// 3. Uses `mode = "resume"` iff the leg has a resumable session, D-25 has not ruled out resume,
///    and `provider_runner.supports_resume(&provider)` is true; otherwise uses `mode = "fallback"`
///    seeded read-only with `brief.md`, last snapshot diff, `result.json`, and verdicts.
/// 4. Disables `./ask measure` and `./ask done` and mounts the snapshot directory read-only.
/// 5. Stores the audit-only transcript ONLY under `$HX_HOME/legs/<leg-id>/debrief/<id>.jsonl`
///    (`0o444` read-only) plus its content-addressed blob for `ledger.verify()`, and appends
///    `debrief.recorded` (`by: "runner"`). Never writes claims or modifies verdicts.
pub fn run_leg_debrief(
    home: &Path,
    ledger: &mut Ledger,
    leg_id: &str,
    provider_runner: &dyn DebriefProviderRunner,
    owner_turns: &[DebriefTurn],
) -> Result<DebriefResult> {
    let leg = load_leg_row(ledger, leg_id)?;

    // 1. Refuse grading sessions (S3/S8) and running/starting legs immediately (D63, M6-T07).
    if leg.purpose == "grade" {
        return Err(BenchError::Refused(format!(
            "grade_leg_refused: cannot debrief grading session leg '{leg_id}' (S3/S8)"
        )));
    }
    if matches!(leg.state.as_str(), "running" | "starting") {
        return Err(BenchError::Refused(format!(
            "leg_running: cannot debrief leg '{leg_id}' while in state '{}' (D63)",
            leg.state
        )));
    }

    // 2. Resolve leg's privacy class and verify provider clearance (D36, D64).
    let (leg_class_str, leg_sealed_to) = match leg.question.as_deref() {
        Some(qid) => {
            let row: Option<(String, Option<String>)> = ledger
                .connection()
                .query_row(
                    "SELECT class, sealed_to FROM question WHERE id = ?1",
                    [qid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            row.unwrap_or_else(|| ("private".to_string(), None))
        }
        None => ("private".to_string(), None),
    };
    let record_class = RecordClass::from_parts(Some(&leg_class_str), leg_sealed_to.as_deref())?;
    let clearance = compute_vendor_clearance(ledger, &leg.provider)?;
    if !clearance.allows_record(&record_class) {
        return Err(BenchError::Refused(format!(
            "class: provider '{}' (clearance '{}') is not cleared to debrief leg '{}' (class '{}') (D64)",
            leg.provider,
            clearance.clearance.as_str(),
            leg_id,
            leg_class_str
        )));
    }

    let is_private_or_stricter = record_class.level() >= PrivacyClass::Private;
    let web_search_disabled = is_private_or_stricter || clearance.web_search_disabled_required;
    let vendor_feedback_disabled = is_private_or_stricter;

    // 3. Determine resume vs fallback (D-25 + resumable session + runner capability).
    //    Fail closed on missing / `"unknown"` / `"no"` D-25: require explicit `answer == "yes"`
    //    (M6.md:110) before using `DebriefMode::Resume`.
    let d25_allows_resume = ledger
        .get_state(&format!("doctor:D-25:{}", leg.provider))?
        .and_then(|v| {
            v.get("answer")
                .and_then(Value::as_str)
                .map(|a| a.eq_ignore_ascii_case("yes"))
        })
        .unwrap_or(false);

    let resumable_session = leg
        .session
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let mode = if d25_allows_resume
        && resumable_session.is_some()
        && provider_runner.supports_resume(&leg.provider)
    {
        DebriefMode::Resume
    } else {
        DebriefMode::Fallback
    };

    let debrief_id = ledger.next_id("db")?;
    let seed = collect_leg_seed(home, ledger, leg_id, &leg)?;

    // 4. Materialize read-only snapshot directory under `$HX_HOME/legs/<leg-id>/debrief/snapshots/<id>/`.
    let debrief_dir = home.join("legs").join(leg_id).join("debrief");
    let snapshot_dir = debrief_dir.join("snapshots").join(&debrief_id);
    materialize_readonly_snapshot(&snapshot_dir, &seed)?;

    let launch_context = DebriefLaunchContext {
        debrief_id: debrief_id.clone(),
        leg_id: leg_id.to_string(),
        provider: leg.provider.clone(),
        family: leg.family.clone(),
        model: leg.model.clone(),
        leg_class: leg_class_str,
        mode,
        resume_session_id: if mode == DebriefMode::Resume {
            resumable_session
        } else {
            None
        },
        snapshot_dir: snapshot_dir.clone(),
        disabled_ask_verbs: vec!["measure".to_string(), "done".to_string()],
        read_only_snapshot: true,
        web_search_disabled,
        vendor_feedback_disabled,
        fallback_seed: if mode == DebriefMode::Fallback {
            Some(seed)
        } else {
            None
        },
    };

    // Lock snapshot directory read-only (`0o555`) during session execution, restoring `0o755`
    // immediately afterwards (files inside remain `0o444`) so cleanup/tempdirs work cleanly.
    set_dir_readonly(&snapshot_dir, true)?;
    let started_at: DateTime<Utc> = Utc::now();
    let session_res = provider_runner.run_debrief_session(&launch_context, owner_turns);
    let _ = set_dir_readonly(&snapshot_dir, false);
    let output = session_res?;
    let ended_at: DateTime<Utc> = Utc::now();

    if output.responses.len() != owner_turns.len() {
        return Err(BenchError::InvalidJob(format!(
            "debrief runner returned {} response(s) for {} owner turn(s)",
            output.responses.len(),
            owner_turns.len()
        )));
    }

    // 5. Build audit-only JSONL transcript.
    let mut transcript_lines = Vec::with_capacity(owner_turns.len() * 2);
    let mut jsonl_buf = String::new();
    let header_line = json!({
        "v": 1,
        "kind": "debrief_header",
        "debrief_id": debrief_id,
        "leg_id": leg_id,
        "mode": mode.as_str(),
        "provider": leg.provider,
        "disabled_ask_verbs": launch_context.disabled_ask_verbs,
        "read_only_snapshot": true,
        "web_search_disabled": web_search_disabled,
        "vendor_feedback_disabled": vendor_feedback_disabled,
        "started_at": started_at.to_rfc3339(),
        "ended_at": ended_at.to_rfc3339(),
    });
    jsonl_buf.push_str(&serde_json::to_string(&header_line)?);
    jsonl_buf.push('\n');

    for (idx, (turn, reply)) in owner_turns.iter().zip(output.responses.iter()).enumerate() {
        let turn_num = idx + 1;
        let owner_entry = DebriefTranscriptLine {
            turn: turn_num,
            role: "owner".to_string(),
            content: turn.prompt.clone(),
            at: started_at.to_rfc3339(),
        };
        let leg_entry = DebriefTranscriptLine {
            turn: turn_num,
            role: "leg".to_string(),
            content: reply.clone(),
            at: ended_at.to_rfc3339(),
        };
        jsonl_buf.push_str(&serde_json::to_string(&owner_entry)?);
        jsonl_buf.push('\n');
        jsonl_buf.push_str(&serde_json::to_string(&leg_entry)?);
        jsonl_buf.push('\n');
        transcript_lines.push(owner_entry);
        transcript_lines.push(leg_entry);
    }

    let jsonl_bytes = jsonl_buf.as_bytes();
    let transcript_hash = ledger.store_blob(jsonl_bytes)?;
    debug_assert_eq!(transcript_hash, sha256_hex(jsonl_bytes));

    // Write read-only (`0o444`) audit transcript file at `$HX_HOME/legs/<leg-id>/debrief/<id>.jsonl`.
    fs::create_dir_all(&debrief_dir)?;
    let transcript_path = debrief_dir.join(format!("{debrief_id}.jsonl"));
    fs::write(&transcript_path, jsonl_bytes)?;
    set_file_readonly(&transcript_path)?;

    let computed_turn_mins: f64 = owner_turns.iter().filter_map(|t| t.duration_minutes).sum();
    let duration_minutes = output
        .duration_minutes
        .unwrap_or_else(|| {
            if computed_turn_mins > 0.0 {
                computed_turn_mins
            } else {
                ((ended_at - started_at).num_milliseconds().max(0) as f64) / 60_000.0
            }
        })
        .max(0.0);

    // 6. Append `debrief.recorded` (`by: "runner"`). Metadata + hash ONLY; never writes any claim!
    let mut ev_data = json!({
        "id": debrief_id,
        "leg": leg_id,
        "mode": mode.as_str(),
        "provider": leg.provider,
        "transcript": transcript_hash,
        "started_at": started_at.to_rfc3339(),
        "ended_at": ended_at.to_rfc3339(),
        "seconds": duration_minutes * 60.0,
        "turns": owner_turns.len(),
    });
    if let Some(qd) = output.quota_delta {
        ev_data
            .as_object_mut()
            .unwrap()
            .insert("quota_delta".to_string(), json!(qd));
    }
    let ev = ledger.append("debrief.recorded", "runner", ev_data)?;

    // Record owner-initiated debrief quota usage in `quota.sampled` when reported.
    if let Some(qd) = output.quota_delta {
        if qd.is_finite() && qd >= 0.0 {
            let _ = ledger.append(
                "quota.sampled",
                "runner",
                json!({
                    "provider": leg.provider,
                    "window": "debrief",
                    "used": qd,
                    "source": "debrief",
                    "leg": leg_id,
                    "usable_for_planning": false,
                }),
            );
        }
    }

    Ok(DebriefResult {
        debrief_id,
        leg_id: leg_id.to_string(),
        mode,
        provider: leg.provider,
        transcript_path,
        transcript_hash,
        event_seq: ev.seq,
        launch_context,
        turns: transcript_lines,
        duration_minutes,
        quota_delta: output.quota_delta,
    })
}

fn load_leg_row(ledger: &Ledger, leg_id: &str) -> Result<LegRow> {
    let row: Option<LegRow> = ledger
        .connection()
        .query_row(
            "SELECT purpose, question, family, provider, model, base_commit, brief_hash, \
                    session, state, commit_hash, result_hash \
             FROM leg WHERE id = ?1",
            [leg_id],
            |r| {
                Ok(LegRow {
                    purpose: r.get(0)?,
                    question: r.get(1)?,
                    family: r.get(2)?,
                    provider: r.get(3)?,
                    model: r.get(4)?,
                    base_commit: r.get(5)?,
                    brief_hash: r.get(6)?,
                    session: r.get(7)?,
                    state: r.get(8)?,
                    commit_hash: r.get(9)?,
                    result_hash: r.get(10)?,
                })
            },
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    row.ok_or_else(|| BenchError::Core(hx_core::HxCoreError::NotFound(format!("leg '{leg_id}'"))))
}

fn collect_leg_seed(
    home: &Path,
    ledger: &Ledger,
    leg_id: &str,
    leg: &LegRow,
) -> Result<DebriefFallbackSeed> {
    let brief_md = if !leg.brief_hash.is_empty() {
        ledger
            .read_blob(&leg.brief_hash)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_default()
    } else {
        String::new()
    };

    let result_json = leg
        .result_hash
        .as_deref()
        .and_then(|h| ledger.read_blob(h).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());

    let snapshot_diff =
        compute_leg_snapshot_diff(home, &leg.base_commit, leg.commit_hash.as_deref());

    let mut verdicts = Vec::new();
    {
        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT v.id, v.series, v.outcome, v.mean, v.se, v.jobs_used, v.origin, v.rung, v.at \
                 FROM verdict v \
                 JOIN series s ON v.series = s.id \
                 WHERE s.leg = ?1 AND s.use <> 'exploit' \
                 ORDER BY v.at ASC, v.id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([leg_id], |r| {
                Ok(DebriefVerdictSummary {
                    id: r.get(0)?,
                    series: r.get(1)?,
                    outcome: r.get(2)?,
                    mean: r.get(3)?,
                    se: r.get(4)?,
                    jobs_used: r.get(5)?,
                    origin: r.get(6)?,
                    rung: r.get(7)?,
                    at: r.get(8)?,
                })
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        for row in rows {
            verdicts.push(row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?);
        }
    }

    Ok(DebriefFallbackSeed {
        brief_md,
        snapshot_diff,
        result_json,
        verdicts,
    })
}

/// Computes a read-only diff from `$HX_HOME/source.git` (never invokes `git` inside a worker clone).
fn compute_leg_snapshot_diff(
    home: &Path,
    base_commit: &str,
    snapshot_commit: Option<&str>,
) -> String {
    let Some(snap) = snapshot_commit.filter(|s| !s.is_empty()) else {
        return "(no snapshot commit recorded)".to_string();
    };
    if base_commit.is_empty() {
        return format!("snapshot commit: {snap} (no base commit recorded)");
    }
    if base_commit == snap {
        return "(no changes relative to base commit)".to_string();
    }
    if !is_valid_git_hex_sha(base_commit) || !is_valid_git_hex_sha(snap) {
        return "(invalid commit SHA for diff)".to_string();
    }
    let source_git = home.join("source.git");
    if source_git.join("HEAD").exists() {
        if let Ok(out) = Command::new("git")
            .arg("-c")
            .arg("diff.external=")
            .arg("--git-dir")
            .arg(&source_git)
            .arg("diff")
            .arg("--no-ext-diff")
            .arg(base_commit)
            .arg(snap)
            .arg("--")
            .env_clear()
            .env("PATH", default_safe_path())
            .env("LANG", "C.UTF-8")
            .stdin(Stdio::null())
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).into_owned();
                if !text.trim().is_empty() {
                    return text;
                }
            }
        }
    }
    format!("diff {base_commit}..{snap}")
}

fn materialize_readonly_snapshot(snapshot_dir: &Path, seed: &DebriefFallbackSeed) -> Result<()> {
    fs::create_dir_all(snapshot_dir)?;

    let brief_path = snapshot_dir.join("brief.md");
    fs::write(&brief_path, seed.brief_md.as_bytes())?;
    set_file_readonly(&brief_path)?;

    let diff_path = snapshot_dir.join("diff.patch");
    fs::write(&diff_path, seed.snapshot_diff.as_bytes())?;
    set_file_readonly(&diff_path)?;

    let result_path = snapshot_dir.join("result.json");
    let result_bytes = match &seed.result_json {
        Some(v) => serde_json::to_vec_pretty(v)?,
        None => b"null\n".to_vec(),
    };
    fs::write(&result_path, &result_bytes)?;
    set_file_readonly(&result_path)?;

    let verdicts_path = snapshot_dir.join("verdicts.json");
    let verdicts_bytes = serde_json::to_vec_pretty(&seed.verdicts)?;
    fs::write(&verdicts_path, &verdicts_bytes)?;
    set_file_readonly(&verdicts_path)?;

    Ok(())
}

fn set_file_readonly(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        fs::set_permissions(path, fs::Permissions::from_mode(0o444))?;
    }
    #[cfg(not(unix))]
    {
        let mut perms = fs::metadata(path)?.permissions();
        perms.set_readonly(true);
        fs::set_permissions(path, perms)?;
    }
    Ok(())
}

fn set_dir_readonly(dir: &Path, readonly: bool) -> Result<()> {
    #[cfg(unix)]
    {
        let mode = if readonly { 0o555 } else { 0o755 };
        fs::set_permissions(dir, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, readonly);
    }
    Ok(())
}
