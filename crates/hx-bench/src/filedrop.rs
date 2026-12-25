//! File drop channel (`outbox/` -> supervisor -> `inbox/`) and `./ask` client logic
//! (M1-03, 01-architecture.md §5 & §6, 02-data-model.md §8 & §9.2, 04-measuring-service.md §4.2).
//!
//! Covers:
//! - Envelope validation (`v=1`, `id`, `verb`, `question`, max 64 KiB)
//! - All 6 verbs: `check`, `measure`, `runs`, `facts`, `note`, `done`
//! - `(leg, id)` idempotence (same body -> cached answer; different body -> `error: id_reused`)
//! - Unparseable files moved to `outbox/bad/`
//! - Card allowance enforcement (default 3 accepted requests per leg, 1 queued at a time)
//! - Origin rules on `note` (`measured` refused -> `origin`; `derived` without valid evidence -> `guessed`)
//! - `done --waiting` requires an active/queued job (`nothing_to_wait_for`)
//! - `done` validates `result.json` (02-data-model.md §9.2)
//! - Atomic write-by-rename for `outbox/<id>.json` and `inbox/<id>.json`

use crate::common::{atomic_write_bytes, hash_bytes, BenchError, Result};
use crate::worker_zone::{snapshot_and_commit, write_inbox_file, SnapshotCause, SnapshotOutcome};
use chrono::Utc;
use hx_core::{sha256_hex, to_canonical_json, Ledger};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Maximum size of a file-drop request JSON file in bytes (02-data-model.md §8.1).
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// Maximum characters allowed in a `note` claim statement (02-data-model.md §8.6).
pub const MAX_NOTE_STATEMENT_CHARS: usize = 600;

/// Maximum characters allowed in `result.json` summary (02-data-model.md §9.2).
pub const MAX_RESULT_SUMMARY_CHARS: usize = 400;

/// Default `./ask` wait timeout in seconds (02-data-model.md §8.1).
pub const DEFAULT_ASK_TIMEOUT_SECS: u64 = 20;

/// Default card allowance per leg (04-measuring-service.md §4.2).
pub const DEFAULT_CARD_ALLOWANCE: u32 = 3;

static REQ_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Generate an 8-character lowercase hexadecimal request ID (02-data-model.md §8.1).
pub fn generate_request_id() -> String {
    let seq = REQ_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let seed = format!("{}:{}:{}", std::process::id(), nanos, seq);
    let digest = hash_bytes(seed.as_bytes());
    digest[..8].to_string()
}

/// Validates a file-drop request id (non-empty ASCII alphanumeric / `_` / `-`, no path traversal).
pub fn is_valid_request_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Parse the leg's question id from `brief.md` header line (02-data-model.md §9.1, 05-work-lifecycle.md §8.3–§8.4).
///
/// Supports `question q12`, `question: q12`, `question:q12`, and `question=q12`.
pub fn parse_question_from_brief(brief_path: &Path) -> Option<String> {
    let text = fs::read_to_string(brief_path).ok()?;
    let trim_id = |s: &str| {
        s.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
            .to_string()
    };
    for line in text.lines().take(5) {
        let tokens: Vec<&str> = line
            .split(|c: char| c.is_whitespace() || c == ',' || c == '|' || c == ';')
            .filter(|t| !t.is_empty())
            .collect();
        for (i, &tok) in tokens.iter().enumerate() {
            let lower = tok.to_ascii_lowercase();
            if lower == "question" || lower == "question:" || lower == "question=" {
                if let Some(&next) = tokens.get(i + 1) {
                    let id = trim_id(next);
                    if !id.is_empty() {
                        return Some(id);
                    }
                }
            } else if let Some(rest) = lower
                .strip_prefix("question:")
                .or_else(|| lower.strip_prefix("question="))
            {
                let offset = tok.len() - rest.len();
                let id = trim_id(&tok[offset..]);
                if !id.is_empty() {
                    return Some(id);
                }
            }
        }
    }
    None
}

/// Filter clause for `runs` verb (02-data-model.md §8.4).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunsWhere {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// Request envelope written to `outbox/<id>.json` (02-data-model.md §8.1–§8.7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileDropRequest {
    pub v: u32,
    pub id: String,
    pub verb: String,
    pub question: String,

    // check / measure
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,

    // measure
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blind_spot: Option<String>,

    // runs
    #[serde(rename = "where", skip_serializing_if = "Option::is_none")]
    pub where_clause: Option<RunsWhere>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<bool>,

    // facts
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,

    // note
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim: Option<Value>,

    // done
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<Vec<String>>,
}

impl FileDropRequest {
    pub fn new(
        id: impl Into<String>,
        verb: impl Into<String>,
        question: impl Into<String>,
    ) -> Self {
        Self {
            v: 1,
            id: id.into(),
            verb: verb.into(),
            question: question.into(),
            note: None,
            kind: None,
            switch: None,
            removes: None,
            blind_spot: None,
            where_clause: None,
            limit: None,
            telemetry: None,
            topic: None,
            claim: None,
            state: None,
            waiting_for: None,
        }
    }
}

/// Answer envelope written to `inbox/<id>.json` (02-data-model.md §8.1–§8.8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileDropAnswer {
    pub v: u32,
    pub id: String,
    pub status: String,
    #[serde(rename = "final")]
    pub is_final: bool,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub se: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jobs_used: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voided: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closes_nothing: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub withheld: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claims: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board: Option<Vec<Value>>,
}

impl FileDropAnswer {
    pub fn empty(id: impl Into<String>, status: impl Into<String>, is_final: bool) -> Self {
        Self {
            v: 1,
            id: id.into(),
            status: status.into(),
            is_final,
            reason: None,
            detail: None,
            commit: None,
            artifact: None,
            exact: None,
            job: None,
            outcome: None,
            mean: None,
            se: None,
            jobs_used: None,
            verdict: None,
            voided: None,
            closes_nothing: None,
            log: None,
            count: None,
            withheld: None,
            file: None,
            claims: None,
            claim: None,
            origin: None,
            parked: None,
            board: None,
        }
    }

    pub fn error(
        id: impl Into<String>,
        reason: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        let mut ans = Self::empty(id, "error", true);
        ans.reason = Some(reason.into());
        ans.detail = Some(detail.into());
        ans
    }

    pub fn refused(
        id: impl Into<String>,
        reason: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        let mut ans = Self::empty(id, "refused", true);
        ans.reason = Some(reason.into());
        ans.detail = Some(detail.into());
        ans
    }

    /// Exit code required by `./ask` (02-data-model.md §8.1):
    /// 0 for `queued`/`done`, 1 for `refused`/`error`.
    pub fn cli_exit_code(&self) -> i32 {
        match self.status.as_str() {
            "queued" | "done" => 0,
            _ => 1,
        }
    }
}

/// Outcome of the `./ask` client submitting a request and waiting for `inbox/<id>.json`.
#[derive(Debug, Clone)]
pub enum ClientWaitOutcome {
    Answered {
        inbox_path: PathBuf,
        raw_json: String,
        answer: Box<FileDropAnswer>,
    },
    TimedOut {
        expected_inbox_path: PathBuf,
    },
}

/// Write `request` atomically to `<clone_dir>/outbox/<id>.json` and poll `<clone_dir>/inbox/<id>.json`.
///
/// Uses zero credentials and zero network (02-data-model.md §8.1).
pub fn submit_and_wait(
    clone_dir: &Path,
    request: &FileDropRequest,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<ClientWaitOutcome> {
    if !is_valid_request_id(&request.id) {
        return Err(BenchError::InvalidJob(format!(
            "invalid request id '{}'",
            request.id
        )));
    }
    let payload = serde_json::to_vec(request)?;
    if payload.len() > MAX_REQUEST_BYTES {
        return Err(BenchError::InvalidJob(format!(
            "request exceeds {MAX_REQUEST_BYTES} byte limit ({} bytes)",
            payload.len()
        )));
    }

    let outbox_path = clone_dir
        .join("outbox")
        .join(format!("{}.json", request.id));
    atomic_write_bytes(&outbox_path, &payload)?;

    let inbox_path = clone_dir.join("inbox").join(format!("{}.json", request.id));
    let deadline = Instant::now() + timeout;
    loop {
        if inbox_path.exists() {
            if let Ok(raw_json) = fs::read_to_string(&inbox_path) {
                if let Ok(answer) = serde_json::from_str::<FileDropAnswer>(&raw_json) {
                    return Ok(ClientWaitOutcome::Answered {
                        inbox_path,
                        raw_json,
                        answer: Box::new(answer),
                    });
                }
            }
        }
        if Instant::now() >= deadline {
            return Ok(ClientWaitOutcome::TimedOut {
                expected_inbox_path: inbox_path,
            });
        }
        std::thread::sleep(poll_interval);
    }
}

/// Context describing the leg that owns a given clone directory.
#[derive(Debug, Clone)]
pub struct LegFileDropContext {
    pub leg_id: String,
    pub question_id: String,
    /// `"open"`, `"private"`, or `"sealed"`.
    pub question_class: String,
    pub sealed_to: Option<String>,
    pub leg_family: String,
    /// Vendor clearance (`"open"` or `"private"`). `measure` requires `"private"` clearance.
    pub vendor_clearance: String,
    pub base_id: String,
    pub base_commit: String,
    pub card_allowance: u32,
    pub clone_dir: PathBuf,
    pub question_closed: bool,
    pub stale_price: bool,
}

impl LegFileDropContext {
    pub fn can_see_class(&self, record_class: &str, record_sealed_to: Option<&str>) -> bool {
        match record_class {
            "open" => true,
            "private" => self.question_class != "open" && self.vendor_clearance != "open",
            "sealed" => {
                self.question_class != "open"
                    && self.vendor_clearance != "open"
                    && record_sealed_to == Some(self.leg_family.as_str())
            }
            _ => false,
        }
    }
}

/// Result returned by a `check` hook implementation.
#[derive(Debug, Clone)]
pub enum CheckHookOutcome {
    Queued {
        job: Option<String>,
    },
    Done {
        artifact: String,
        exact: bool,
    },
    Refused {
        reason: String,
        detail: String,
        log: Option<String>,
    },
}

/// Result returned by a `measure` hook implementation.
#[derive(Debug, Clone)]
pub enum MeasureHookOutcome {
    Queued { job: String },
    ExistingSeries { answer: Box<FileDropAnswer> },
    Refused { reason: String, detail: String },
}

/// Pluggable backend hooks for `check` and `measure` requests (allows plugging in `BenchService`
/// or a deterministic stub for supervisor/unit tests).
pub trait FileDropHooks {
    fn on_check(
        &mut self,
        ctx: &LegFileDropContext,
        request_id: &str,
        commit: &str,
        note: Option<&str>,
        ledger: &mut Ledger,
    ) -> Result<CheckHookOutcome>;

    fn on_measure(
        &mut self,
        ctx: &LegFileDropContext,
        request_id: &str,
        commit: &str,
        req: &FileDropRequest,
        ledger: &mut Ledger,
    ) -> Result<MeasureHookOutcome>;
}

/// Default lightweight hooks that allocate job IDs via the ledger and queue requests immediately.
#[derive(Default)]
pub struct DefaultFileDropHooks {
    /// Tracks `(base_id, commit)` -> existing `(job_id, answer)` so unchanged commits are not measured twice.
    seen_series: BTreeMap<(String, String), String>,
    pub check_calls: usize,
    pub measure_calls: usize,
}

impl DefaultFileDropHooks {
    pub fn new() -> Self {
        Self::default()
    }
}

impl FileDropHooks for DefaultFileDropHooks {
    fn on_check(
        &mut self,
        _ctx: &LegFileDropContext,
        _request_id: &str,
        _commit: &str,
        _note: Option<&str>,
        _ledger: &mut Ledger,
    ) -> Result<CheckHookOutcome> {
        self.check_calls += 1;
        Ok(CheckHookOutcome::Queued { job: None })
    }

    fn on_measure(
        &mut self,
        ctx: &LegFileDropContext,
        request_id: &str,
        commit: &str,
        req: &FileDropRequest,
        ledger: &mut Ledger,
    ) -> Result<MeasureHookOutcome> {
        let key = (ctx.base_id.clone(), commit.to_string());
        if let Some(existing_job) = self.seen_series.get(&key) {
            let mut ans = FileDropAnswer::empty(request_id, "queued", false);
            ans.job = Some(existing_job.clone());
            ans.commit = Some(commit.to_string());
            return Ok(MeasureHookOutcome::ExistingSeries {
                answer: Box::new(ans),
            });
        }
        self.measure_calls += 1;
        let job_id = ledger.next_id("j")?;
        let series_id = ledger.next_id("s")?;
        let use_kind = req.kind.as_deref().unwrap_or("candidate");

        // Record artifact placeholder only if needed so series/job can be linked cleanly if desired,
        // or return queued job ID directly. Here we record in seen_series to enforce dedup.
        let _ = series_id;
        let _ = use_kind;
        self.seen_series.insert(key, job_id.clone());
        Ok(MeasureHookOutcome::Queued { job: job_id })
    }
}

/// Record of one processed file-drop request.
#[derive(Debug, Clone)]
pub struct ProcessedRequest {
    pub request_id: String,
    pub verb: Option<String>,
    pub answer: FileDropAnswer,
    pub idempotent_replay: bool,
    pub moved_to_bad: bool,
}

/// Supervisor-side file-drop processor (M1-03, 02-data-model.md §8, 04-measuring-service.md §4.2).
pub struct FileDropProcessor<H: FileDropHooks> {
    hooks: H,
}

impl<H: FileDropHooks> FileDropProcessor<H> {
    pub fn new(hooks: H) -> Self {
        Self { hooks }
    }

    pub fn hooks(&self) -> &H {
        &self.hooks
    }

    pub fn hooks_mut(&mut self) -> &mut H {
        &mut self.hooks
    }

    /// Reconcile `inbox/` after a crash: any answered request in the ledger whose `inbox/<id>.json`
    /// is missing is written again (02-data-model.md §8.1).
    pub fn reconcile_inbox(&self, ctx: &LegFileDropContext, ledger: &Ledger) -> Result<usize> {
        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT id, answer FROM request WHERE leg = ?1 AND status <> 'received' ORDER BY received_at ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([&ctx.leg_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let inbox_dir = ctx.clone_dir.join("inbox");
        let mut rewritten = 0usize;
        for row in rows {
            let (id, answer_json) =
                row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let path = inbox_dir.join(format!("{id}.json"));
            if !path.exists() {
                write_inbox_file(&inbox_dir, &format!("{id}.json"), answer_json.as_bytes())?;
                rewritten += 1;
            }
        }
        Ok(rewritten)
    }

    /// Process all pending request files in `<clone_dir>/outbox/`.
    pub fn process_outbox(
        &mut self,
        ctx: &LegFileDropContext,
        source_git: &Path,
        editable_patterns: &[String],
        blind_spots: &[String],
        ledger: &mut Ledger,
    ) -> Result<Vec<ProcessedRequest>> {
        let outbox_dir = ctx.clone_dir.join("outbox");
        if !outbox_dir.exists() {
            return Ok(Vec::new());
        }

        let mut files: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(&outbox_dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if !meta.is_file() {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            // Ignore temp files written by atomic rename and non-json files.
            if name_str.starts_with('.') || !name_str.ends_with(".json") {
                continue;
            }
            files.push(path);
        }
        files.sort();

        let mut results = Vec::new();
        for path in files {
            let processed = self.process_single_file(
                &path,
                ctx,
                source_git,
                editable_patterns,
                blind_spots,
                ledger,
            )?;
            results.push(processed);
        }
        Ok(results)
    }

    fn process_single_file(
        &mut self,
        file_path: &Path,
        ctx: &LegFileDropContext,
        source_git: &Path,
        editable_patterns: &[String],
        blind_spots: &[String],
        ledger: &mut Ledger,
    ) -> Result<ProcessedRequest> {
        let inbox_dir = ctx.clone_dir.join("inbox");
        let stem_id = file_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| is_valid_request_id(s));

        // 1. Enforce 64 KiB maximum size (02-data-model.md §8.1).
        let meta = fs::symlink_metadata(file_path)?;
        if meta.len() as usize > MAX_REQUEST_BYTES {
            move_to_bad(file_path, &ctx.clone_dir.join("outbox"))?;
            let id = stem_id.unwrap_or_else(|| "unknown".to_string());
            let ans = FileDropAnswer::error(
                &id,
                "too_large",
                format!("request exceeds {MAX_REQUEST_BYTES} byte limit"),
            );
            if id != "unknown" {
                write_inbox_answer(&inbox_dir, &ans)?;
            }
            return Ok(ProcessedRequest {
                request_id: id,
                verb: None,
                answer: ans,
                idempotent_replay: false,
                moved_to_bad: true,
            });
        }

        // 2. Parse raw JSON envelope.
        let bytes = fs::read(file_path)?;
        let raw_val: Value = match serde_json::from_slice::<Value>(&bytes) {
            Ok(v) if v.is_object() => v,
            _ => {
                move_to_bad(file_path, &ctx.clone_dir.join("outbox"))?;
                let id = stem_id.unwrap_or_else(|| "unknown".to_string());
                let ans = FileDropAnswer::error(
                    &id,
                    "bad_request",
                    "request file is not valid JSON object",
                );
                if id != "unknown" {
                    write_inbox_answer(&inbox_dir, &ans)?;
                }
                return Ok(ProcessedRequest {
                    request_id: id,
                    verb: None,
                    answer: ans,
                    idempotent_replay: false,
                    moved_to_bad: true,
                });
            }
        };

        let req: FileDropRequest = match serde_json::from_value(raw_val.clone()) {
            Ok(r) => r,
            Err(e) => {
                move_to_bad(file_path, &ctx.clone_dir.join("outbox"))?;
                let id = raw_val
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| is_valid_request_id(s))
                    .map(ToOwned::to_owned)
                    .or(stem_id)
                    .unwrap_or_else(|| "unknown".to_string());
                let ans = FileDropAnswer::error(
                    &id,
                    "bad_request",
                    format!("invalid request envelope: {e}"),
                );
                if id != "unknown" {
                    write_inbox_answer(&inbox_dir, &ans)?;
                }
                return Ok(ProcessedRequest {
                    request_id: id,
                    verb: None,
                    answer: ans,
                    idempotent_replay: false,
                    moved_to_bad: true,
                });
            }
        };

        if req.v != 1 || !is_valid_request_id(&req.id) {
            move_to_bad(file_path, &ctx.clone_dir.join("outbox"))?;
            let id = if is_valid_request_id(&req.id) {
                req.id.clone()
            } else {
                stem_id.unwrap_or_else(|| "unknown".to_string())
            };
            let ans =
                FileDropAnswer::error(&id, "bad_request", "request requires v=1 and valid id");
            if id != "unknown" {
                write_inbox_answer(&inbox_dir, &ans)?;
            }
            return Ok(ProcessedRequest {
                request_id: id,
                verb: Some(req.verb),
                answer: ans,
                idempotent_replay: false,
                moved_to_bad: true,
            });
        }

        // 3. Idempotence check keyed on `(leg, id)` (02-data-model.md §8.1).
        let canonical = to_canonical_json(&raw_val)?;
        let body_hash = sha256_hex(canonical.as_bytes());
        let existing = lookup_request(ledger, &ctx.leg_id, &req.id)?;

        let already_recorded =
            if let Some((stored_hash, stored_status, stored_answer_json)) = existing {
                if stored_hash != body_hash {
                    let ans = FileDropAnswer::error(
                        &req.id,
                        "id_reused",
                        "request id was already used with a different body",
                    );
                    write_inbox_answer(&inbox_dir, &ans)?;
                    let _ = fs::remove_file(file_path);
                    return Ok(ProcessedRequest {
                        request_id: req.id,
                        verb: Some(req.verb),
                        answer: ans,
                        idempotent_replay: false,
                        moved_to_bad: false,
                    });
                }
                if stored_status != "received" {
                    let stored_answer: FileDropAnswer = serde_json::from_str(&stored_answer_json)?;
                    write_inbox_answer(&inbox_dir, &stored_answer)?;
                    let _ = fs::remove_file(file_path);
                    return Ok(ProcessedRequest {
                        request_id: req.id,
                        verb: Some(req.verb),
                        answer: stored_answer,
                        idempotent_replay: true,
                        moved_to_bad: false,
                    });
                }
                // Crash recovery: `request.received` was appended before crash, answer was not yet recorded.
                true
            } else {
                false
            };

        // 4. Record `request.received` before executing (02-data-model.md §4 & §5.4).
        if !already_recorded {
            ledger.append(
                "request.received",
                "runner",
                json!({
                    "leg": ctx.leg_id,
                    "request": req.id,
                    "verb": req.verb,
                    "body": raw_val,
                }),
            )?;
        }

        // 5. Question check (02-data-model.md §8.1 & §8.8).
        let answer = if req.question != ctx.question_id {
            FileDropAnswer::error(
                &req.id,
                "wrong_question",
                format!(
                    "request question '{}' does not match leg question '{}'",
                    req.question, ctx.question_id
                ),
            )
        } else {
            match req.verb.as_str() {
                "check" => self.handle_check(&req, ctx, source_git, editable_patterns, ledger)?,
                "measure" => self.handle_measure(
                    &req,
                    ctx,
                    source_git,
                    editable_patterns,
                    blind_spots,
                    ledger,
                )?,
                "runs" => self.handle_runs(&req, ctx, ledger)?,
                "facts" => self.handle_facts(&req, ctx, ledger)?,
                "note" => self.handle_note(&req, ctx, ledger)?,
                "done" => self.handle_done(&req, ctx, source_git, editable_patterns, ledger)?,
                other => {
                    FileDropAnswer::error(&req.id, "bad_request", format!("unknown verb '{other}'"))
                }
            }
        };

        // 6. Append `request.answered` FIRST, then atomically write `inbox/<id>.json`.
        update_request_answer(ledger, &ctx.clone_dir, &ctx.leg_id, &req.id, &answer)?;
        let _ = fs::remove_file(file_path);

        Ok(ProcessedRequest {
            request_id: req.id,
            verb: Some(req.verb),
            answer,
            idempotent_replay: false,
            moved_to_bad: false,
        })
    }

    fn handle_check(
        &mut self,
        req: &FileDropRequest,
        ctx: &LegFileDropContext,
        source_git: &Path,
        editable_patterns: &[String],
        ledger: &mut Ledger,
    ) -> Result<FileDropAnswer> {
        if ctx.question_closed {
            return Ok(FileDropAnswer::refused(
                &req.id,
                "closed",
                "question is closed or leg is ending",
            ));
        }
        let snap = snapshot_and_commit(
            source_git,
            &ctx.clone_dir,
            &ctx.leg_id,
            &ctx.base_commit,
            editable_patterns,
            SnapshotCause::Check,
            Some(ledger),
            Some(&req.id),
        )?;
        let commit = match snap {
            SnapshotOutcome::Refused { detail, .. } => {
                return Ok(FileDropAnswer::refused(&req.id, "path", detail));
            }
            SnapshotOutcome::Committed { commit, .. } => commit,
        };

        match self
            .hooks
            .on_check(ctx, &req.id, &commit, req.note.as_deref(), ledger)?
        {
            CheckHookOutcome::Queued { job } => {
                let mut ans = FileDropAnswer::empty(&req.id, "queued", false);
                ans.commit = Some(commit);
                ans.job = job;
                Ok(ans)
            }
            CheckHookOutcome::Done { artifact, exact } => {
                let mut ans = FileDropAnswer::empty(&req.id, "done", true);
                ans.commit = Some(commit);
                ans.artifact = Some(artifact);
                ans.exact = Some(exact);
                Ok(ans)
            }
            CheckHookOutcome::Refused {
                reason,
                detail,
                log,
            } => {
                let mut ans = FileDropAnswer::refused(&req.id, reason, detail);
                ans.commit = Some(commit);
                ans.log = log;
                Ok(ans)
            }
        }
    }

    fn handle_measure(
        &mut self,
        req: &FileDropRequest,
        ctx: &LegFileDropContext,
        source_git: &Path,
        editable_patterns: &[String],
        blind_spots: &[String],
        ledger: &mut Ledger,
    ) -> Result<FileDropAnswer> {
        if ctx.question_closed {
            return Ok(FileDropAnswer::refused(
                &req.id,
                "closed",
                "question is closed or leg is ending",
            ));
        }
        if ctx.vendor_clearance == "open" {
            return Ok(FileDropAnswer::refused(
                &req.id,
                "class",
                "vendor clearance is open-only; measure is private",
            ));
        }
        if ctx.stale_price {
            return Ok(FileDropAnswer::refused(
                &req.id,
                "stale_price",
                "question cites a stale price that must be measured again",
            ));
        }

        let kind = match req.kind.as_deref() {
            Some(k @ ("candidate" | "ceiling" | "trace")) => k,
            Some(other) => {
                return Ok(FileDropAnswer::error(
                    &req.id,
                    "bad_request",
                    format!("invalid measure kind '{other}'"),
                ));
            }
            None => {
                return Ok(FileDropAnswer::error(
                    &req.id,
                    "bad_request",
                    "measure requires kind (candidate, ceiling, or trace)",
                ));
            }
        };

        if kind == "ceiling"
            && req
                .removes
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
        {
            return Ok(FileDropAnswer::error(
                &req.id,
                "bad_request",
                "ceiling measure requires non-empty 'removes'",
            ));
        }

        if let Some(ref bs) = req.blind_spot {
            if !blind_spots.iter().any(|b| b == bs) {
                return Ok(FileDropAnswer::refused(
                    &req.id,
                    "blind_spot",
                    format!("blind_spot '{bs}' is not declared in pack"),
                ));
            }
        }

        // Enforce card allowance: one queued at a time, and at most `card_allowance` accepted measures (04 §4.2).
        let (accepted_count, has_in_flight) = query_measure_allowance_state(ledger, &ctx.leg_id)?;
        if has_in_flight {
            return Ok(FileDropAnswer::refused(
                &req.id,
                "one_at_a_time",
                "leg already has a measure request queued or awaiting verdict",
            ));
        }
        if accepted_count >= ctx.card_allowance {
            return Ok(FileDropAnswer::refused(
                &req.id,
                "allowance",
                format!(
                    "leg card allowance exhausted ({accepted_count}/{})",
                    ctx.card_allowance
                ),
            ));
        }

        // Snapshot & commit (D3, 01-architecture.md §6).
        let snap = snapshot_and_commit(
            source_git,
            &ctx.clone_dir,
            &ctx.leg_id,
            &ctx.base_commit,
            editable_patterns,
            SnapshotCause::Measure,
            Some(ledger),
            Some(&req.id),
        )?;
        let commit = match snap {
            SnapshotOutcome::Refused { detail, .. } => {
                return Ok(FileDropAnswer::refused(&req.id, "path", detail));
            }
            SnapshotOutcome::Committed { commit, .. } => commit,
        };

        // Refuse commits marked non-exact forever when requested as candidate (M0-T05).
        if kind == "candidate" && ledger.is_never_exact(&commit)? {
            return Ok(FileDropAnswer::refused(
                &req.id,
                "marked_ceiling",
                "commit was previously built as a ceiling arm and cannot be measured as candidate",
            ));
        }

        match self.hooks.on_measure(ctx, &req.id, &commit, req, ledger)? {
            MeasureHookOutcome::Queued { job } => {
                let mut ans = FileDropAnswer::empty(&req.id, "queued", false);
                ans.job = Some(job);
                ans.commit = Some(commit);
                Ok(ans)
            }
            MeasureHookOutcome::ExistingSeries { mut answer } => {
                answer.id = req.id.clone();
                Ok(*answer)
            }
            MeasureHookOutcome::Refused { reason, detail } => {
                let mut ans = FileDropAnswer::refused(&req.id, reason, detail);
                ans.commit = Some(commit);
                Ok(ans)
            }
        }
    }

    fn handle_runs(
        &self,
        req: &FileDropRequest,
        ctx: &LegFileDropContext,
        ledger: &Ledger,
    ) -> Result<FileDropAnswer> {
        let filter = req.where_clause.clone().unwrap_or_default();
        let limit = req.limit.unwrap_or(200).min(10_000);
        let include_telemetry = req.telemetry.unwrap_or(false);

        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT t.id, t.job, t.idx, t.arm, t.role, t.artifact, t.lead_in, t.interrupted, \
                        t.score, t.process_age_s, t.setup_s, t.path, t.start_temp_c, t.seconds, \
                        t.counters, t.telemetry_hash, t.started_at, \
                        j.series, j.state, j.commit_hash, j.evaluator_id, j.protocol_version, \
                        s.use, s.question, s.leg, s.base, \
                        q.class, q.sealed_to, \
                        (SELECT COUNT(1) FROM verdict v WHERE v.series = j.series) AS look_count, \
                        (SELECT COUNT(1) FROM verdict v WHERE v.series = j.series AND v.outcome <> 'continue') AS final_verdict_count \
                 FROM trial t \
                 JOIN job j ON j.id = t.job \
                 JOIN series s ON s.id = j.series \
                 LEFT JOIN question q ON q.id = s.question \
                 ORDER BY t.started_at DESC, t.id DESC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let mut visible_lines: Vec<String> = Vec::new();
        let mut withheld = 0usize;
        let mut telemetry_hashes: Vec<(String, String)> = Vec::new();

        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)? != 0,
                    r.get::<_, i64>(7)? != 0,
                    r.get::<_, Option<f64>>(8)?,
                    r.get::<_, Option<f64>>(9)?,
                    r.get::<_, Option<f64>>(10)?,
                    r.get::<_, Option<String>>(11)?,
                    r.get::<_, Option<f64>>(12)?,
                    r.get::<_, Option<f64>>(13)?,
                    r.get::<_, Option<String>>(14)?,
                    r.get::<_, Option<String>>(15)?,
                    r.get::<_, Option<String>>(16)?,
                    r.get::<_, String>(17)?,
                    r.get::<_, String>(18)?,
                    r.get::<_, String>(19)?,
                    r.get::<_, String>(20)?,
                    r.get::<_, i64>(21)?,
                    r.get::<_, String>(22)?,
                    r.get::<_, Option<String>>(23)?,
                    r.get::<_, Option<String>>(24)?,
                    r.get::<_, String>(25)?,
                    r.get::<_, Option<String>>(26)?,
                    r.get::<_, Option<String>>(27)?,
                    r.get::<_, i64>(28)?,
                    r.get::<_, i64>(29)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        for row in rows {
            let (
                id,
                job,
                idx,
                arm,
                role,
                artifact,
                lead_in,
                interrupted,
                score,
                process_age_s,
                setup_s,
                path,
                start_temp_c,
                seconds,
                counters,
                telemetry_hash,
                started_at,
                series,
                job_state,
                commit_hash,
                evaluator_id,
                protocol_version,
                series_use,
                series_question,
                series_leg,
                series_base,
                q_class,
                q_sealed_to,
                look_count,
                final_verdict_count,
            ) = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

            // Apply `where` filter.
            if filter.job.as_deref().is_some_and(|v| v != job) {
                continue;
            }
            if filter.series.as_deref().is_some_and(|v| v != series) {
                continue;
            }
            if filter
                .question
                .as_deref()
                .is_some_and(|v| series_question.as_deref() != Some(v))
            {
                continue;
            }
            if filter.commit.as_deref().is_some_and(|v| v != commit_hash) {
                continue;
            }
            if filter.artifact.as_deref().is_some_and(|v| v != artifact) {
                continue;
            }
            if filter.base.as_deref().is_some_and(|v| v != series_base) {
                continue;
            }

            // Class filter: trial takes its question's class, or `private` if none (02-data-model.md §8.4).
            let effective_class = q_class.as_deref().unwrap_or("private");
            if !ctx.can_see_class(effective_class, q_sealed_to.as_deref()) {
                withheld += 1;
                continue;
            }

            // Sibling leg embargo on same question until judge has ruled (D26, 02-data-model.md §8.4).
            if series_question.as_deref() == Some(ctx.question_id.as_str())
                && series_leg.as_deref().is_some_and(|l| l != ctx.leg_id)
                && final_verdict_count == 0
            {
                withheld += 1;
                continue;
            }

            // Series that has not reached its first look is withheld (except trace trials, 02-data-model.md §8.4).
            if series_use != "trace" && look_count == 0 {
                withheld += 1;
                continue;
            }

            if visible_lines.len() >= limit {
                break;
            }

            let counters_val = counters
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            if include_telemetry {
                if let Some(ref th) = telemetry_hash {
                    telemetry_hashes.push((id.clone(), th.clone()));
                }
            }
            let obj = json!({
                "id": id,
                "job": job,
                "idx": idx,
                "arm": arm,
                "role": role,
                "artifact": artifact,
                "lead_in": lead_in,
                "interrupted": interrupted,
                "score": score,
                "process_age_s": process_age_s,
                "setup_s": setup_s,
                "path": path,
                "start_temp_c": start_temp_c,
                "seconds": seconds,
                "counters": counters_val,
                "telemetry_hash": telemetry_hash,
                "started_at": started_at,
                "series": series,
                "evaluator_id": evaluator_id,
                "protocol_version": protocol_version,
                "job_state": job_state,
            });
            visible_lines.push(serde_json::to_string(&obj)?);
        }

        let inbox_dir = ctx.clone_dir.join("inbox");
        let rel_jsonl = format!("{}.jsonl", req.id);
        let mut content = visible_lines.join("\n");
        if !content.is_empty() {
            content.push('\n');
        }
        write_inbox_file(&inbox_dir, &rel_jsonl, content.as_bytes())?;

        if include_telemetry {
            for (trial_id, hash) in telemetry_hashes {
                if let Ok(blob) = ledger.read_blob(&hash) {
                    let rel = format!("{}/{trial_id}.json", req.id);
                    write_inbox_file(&inbox_dir, &rel, &blob)?;
                }
            }
        }

        let mut ans = FileDropAnswer::empty(&req.id, "done", true);
        ans.count = Some(visible_lines.len());
        ans.withheld = Some(withheld);
        ans.file = Some(format!("inbox/{rel_jsonl}"));
        Ok(ans)
    }

    fn handle_facts(
        &self,
        req: &FileDropRequest,
        ctx: &LegFileDropContext,
        ledger: &Ledger,
    ) -> Result<FileDropAnswer> {
        let topic = req.topic.as_deref().unwrap_or("").trim();

        // Special topic `board` returns who is working on what, never a finding (D29, 02-data-model.md §8.5).
        // Filtered by class & sealed_to so private/sealed questions never leak to open-only legs (08-privacy-and-release.md).
        if topic == "board" {
            let mut stmt = ledger
                .connection()
                .prepare(
                    "SELECT q.id, q.kind, q.pool, q.state, q.class, q.sealed_to, \
                            (SELECT l.family FROM leg l WHERE l.question = q.id AND l.state IN ('starting','running','waiting') ORDER BY l.started_at DESC LIMIT 1) AS family \
                     FROM question q \
                     WHERE q.state IN ('open', 'active', 'waiting') \
                     ORDER BY q.created_at ASC",
                )
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                    ))
                })
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let mut entries = Vec::new();
            for row in rows {
                let (qid, kind, pool, state, class, sealed_to, family) =
                    row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
                if !ctx.can_see_class(&class, sealed_to.as_deref()) {
                    continue;
                }
                entries.push(json!({
                    "question": qid,
                    "kind": kind,
                    "pool": pool,
                    "state": state,
                    "family": family,
                }));
            }
            let mut ans = FileDropAnswer::empty(&req.id, "done", true);
            ans.claims = Some(Vec::new());
            ans.board = Some(entries);
            return Ok(ans);
        }

        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT id, kind, origin, statement, base, stale, scope, value, se, jobs, \
                        evidence, topics, class, sealed_to \
                 FROM claim \
                 WHERE withdrawn = 0 AND embargo IS NULL \
                 ORDER BY added_at ASC, id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, i64>(5)? != 0,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<f64>>(7)?,
                    r.get::<_, Option<f64>>(8)?,
                    r.get::<_, Option<i64>>(9)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, String>(12)?,
                    r.get::<_, Option<String>>(13)?,
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let mut claims = Vec::new();
        for row in rows {
            let (
                id,
                kind,
                origin,
                statement,
                base,
                stale,
                scope,
                value,
                se,
                jobs,
                evidence_json,
                topics_json,
                class,
                sealed_to,
            ) = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

            if !ctx.can_see_class(&class, sealed_to.as_deref()) {
                continue;
            }
            // Base filter (02-data-model.md §8.5): current base, no base, or stale.
            if let Some(ref b) = base {
                if b != &ctx.base_id && !stale {
                    continue;
                }
            }
            if let Some(ref want_kind) = req.kind {
                if want_kind != &kind {
                    continue;
                }
            }
            let topics: Vec<String> = serde_json::from_str(&topics_json).unwrap_or_default();
            if !topic.is_empty() && topic != "*" && !topics.iter().any(|t| t == topic) {
                continue;
            }
            let evidence: Value =
                serde_json::from_str(&evidence_json).unwrap_or_else(|_| json!([]));
            let mut obj = json!({
                "id": id,
                "kind": kind,
                "origin": origin,
                "statement": statement,
                "base": base,
                "stale": stale,
                "scope": scope,
                "evidence": evidence,
            });
            if let Some(v) = value {
                obj["value"] = json!(v);
            }
            if let Some(s) = se {
                obj["se"] = json!(s);
            }
            if let Some(j) = jobs {
                obj["jobs"] = json!(j);
            }
            claims.push(obj);
        }

        let mut ans = FileDropAnswer::empty(&req.id, "done", true);
        ans.claims = Some(claims);
        Ok(ans)
    }

    fn handle_note(
        &self,
        req: &FileDropRequest,
        ctx: &LegFileDropContext,
        ledger: &mut Ledger,
    ) -> Result<FileDropAnswer> {
        let Some(claim_obj) = req.claim.as_ref().and_then(Value::as_object) else {
            return Ok(FileDropAnswer::error(
                &req.id,
                "bad_request",
                "note requires a JSON 'claim' object",
            ));
        };

        let kind = match claim_obj.get("kind").and_then(Value::as_str) {
            Some(k @ ("fact" | "closure" | "card" | "note")) => k,
            Some("price") => {
                return Ok(FileDropAnswer::refused(
                    &req.id,
                    "origin",
                    "price claims come only from ceiling measurements",
                ));
            }
            _ => {
                return Ok(FileDropAnswer::error(
                    &req.id,
                    "bad_request",
                    "claim.kind must be fact, closure, card, or note",
                ));
            }
        };

        let requested_origin = match claim_obj.get("origin").and_then(Value::as_str) {
            Some(o) => o,
            None => {
                return Ok(FileDropAnswer::error(
                    &req.id,
                    "bad_request",
                    "claim.origin is required",
                ));
            }
        };

        // D8: only bench writes `measured`; legs write `guessed` or `derived` (02-data-model.md §8.6).
        if requested_origin == "measured" {
            return Ok(FileDropAnswer::refused(
                &req.id,
                "origin",
                "only the bench writes measured",
            ));
        }
        if !matches!(requested_origin, "guessed" | "derived") {
            return Ok(FileDropAnswer::refused(
                &req.id,
                "origin",
                format!("legs may write only guessed or derived claims, got '{requested_origin}'"),
            ));
        }

        let statement = match claim_obj.get("statement").and_then(Value::as_str) {
            Some(s) if !s.trim().is_empty() && s.chars().count() <= MAX_NOTE_STATEMENT_CHARS => s,
            Some(s) if s.chars().count() > MAX_NOTE_STATEMENT_CHARS => {
                return Ok(FileDropAnswer::error(
                    &req.id,
                    "bad_request",
                    format!("claim.statement exceeds {MAX_NOTE_STATEMENT_CHARS} characters"),
                ));
            }
            _ => {
                return Ok(FileDropAnswer::error(
                    &req.id,
                    "bad_request",
                    "claim.statement must be non-empty",
                ));
            }
        };

        let evidence_ids: Vec<String> = claim_obj
            .get("evidence")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        // Spec 02 §8.6: `derived` needs at least one evidence id that exists and is visible to the leg;
        // otherwise downgrade to `guessed`.
        let effective_origin = if requested_origin == "derived" {
            let has_valid_evidence = evidence_ids
                .iter()
                .any(|eid| evidence_exists_for_leg(ledger, eid, ctx).unwrap_or(false));
            if has_valid_evidence {
                "derived"
            } else {
                "guessed"
            }
        } else {
            "guessed"
        };

        let mut data = claim_obj.clone();
        let claim_id = ledger.next_id("c")?;
        data.insert("id".to_string(), json!(claim_id));
        data.insert("kind".to_string(), json!(kind));
        data.insert("statement".to_string(), json!(statement));
        data.insert("origin".to_string(), json!(effective_origin));
        data.insert("evidence".to_string(), json!(evidence_ids));
        data.insert("class".to_string(), json!(ctx.question_class));
        data.insert("leg".to_string(), json!(ctx.leg_id));
        if let Some(ref sealed) = ctx.sealed_to {
            data.insert("sealed_to".to_string(), json!(sealed));
        }

        match ledger.append("claim.added", "runner", Value::Object(data)) {
            Ok(_) => {
                let mut ans = FileDropAnswer::empty(&req.id, "done", true);
                ans.claim = Some(claim_id);
                ans.origin = Some(effective_origin.to_string());
                Ok(ans)
            }
            Err(hx_core::HxCoreError::Epistemic(msg)) => {
                let reason = if kind == "closure" || msg.contains("closure") {
                    "closure_incomplete"
                } else {
                    "origin"
                };
                Ok(FileDropAnswer::refused(&req.id, reason, msg))
            }
            Err(e) => Err(BenchError::Core(e)),
        }
    }

    fn handle_done(
        &self,
        req: &FileDropRequest,
        ctx: &LegFileDropContext,
        source_git: &Path,
        editable_patterns: &[String],
        ledger: &mut Ledger,
    ) -> Result<FileDropAnswer> {
        let state = req.state.as_deref().unwrap_or("finished");
        match state {
            "waiting" => {
                let active_jobs = find_active_jobs_for_leg(ledger, &ctx.leg_id)?;
                if active_jobs.is_empty() {
                    return Ok(FileDropAnswer::refused(
                        &req.id,
                        "nothing_to_wait_for",
                        "done --waiting requires at least one queued or running job",
                    ));
                }
                let snap = snapshot_and_commit(
                    source_git,
                    &ctx.clone_dir,
                    &ctx.leg_id,
                    &ctx.base_commit,
                    editable_patterns,
                    SnapshotCause::Done,
                    Some(ledger),
                    Some(&req.id),
                )?;
                let commit = match snap {
                    SnapshotOutcome::Refused { detail, .. } => {
                        return Ok(FileDropAnswer::refused(&req.id, "path", detail));
                    }
                    SnapshotOutcome::Committed { commit, .. } => commit,
                };
                let waiting_for = req
                    .waiting_for
                    .clone()
                    .filter(|w| !w.is_empty())
                    .unwrap_or(active_jobs);
                ledger.append(
                    "leg.changed",
                    "runner",
                    json!({
                        "id": ctx.leg_id,
                        "state": "waiting",
                        "waiting_for": waiting_for,
                    }),
                )?;
                let mut ans = FileDropAnswer::empty(&req.id, "done", true);
                ans.parked = Some(true);
                ans.commit = Some(commit);
                Ok(ans)
            }
            "finished" => {
                let result_path = ctx.clone_dir.join("result.json");
                let result_val = match validate_result_json(&result_path, &ctx.question_id) {
                    Ok(v) => v,
                    Err(detail) => {
                        return Ok(FileDropAnswer::refused(&req.id, "result_invalid", detail));
                    }
                };
                let snap = snapshot_and_commit(
                    source_git,
                    &ctx.clone_dir,
                    &ctx.leg_id,
                    &ctx.base_commit,
                    editable_patterns,
                    SnapshotCause::Done,
                    Some(ledger),
                    Some(&req.id),
                )?;
                let snap_commit = match snap {
                    SnapshotOutcome::Refused { detail, .. } => {
                        return Ok(FileDropAnswer::refused(&req.id, "path", detail));
                    }
                    SnapshotOutcome::Committed { commit, .. } => commit,
                };
                let declared_commit = result_val
                    .get("commit")
                    .and_then(Value::as_str)
                    .unwrap_or("last");
                let final_commit = if declared_commit == "last" {
                    snap_commit
                } else {
                    // D31, 02-data-model.md §9.2: a declared commit must actually exist in source_git.
                    match resolve_commit_in_bare(source_git, declared_commit) {
                        Some(resolved) => resolved,
                        None => {
                            return Ok(FileDropAnswer::refused(
                                &req.id,
                                "result_invalid",
                                format!(
                                    "commit: '{declared_commit}' does not exist in harness repository"
                                ),
                            ));
                        }
                    }
                };
                let mut ans = FileDropAnswer::empty(&req.id, "done", true);
                ans.commit = Some(final_commit);
                Ok(ans)
            }
            other => Ok(FileDropAnswer::error(
                &req.id,
                "bad_request",
                format!("done.state must be 'finished' or 'waiting', got '{other}'"),
            )),
        }
    }
}

/// Record an updated `request.answered` event in the ledger and atomically replace `inbox/<id>.json`.
pub fn update_request_answer(
    ledger: &mut Ledger,
    clone_dir: &Path,
    leg_id: &str,
    request_id: &str,
    answer: &FileDropAnswer,
) -> Result<()> {
    let ans_val = serde_json::to_value(answer)?;
    ledger.append(
        "request.answered",
        "runner",
        json!({
            "leg": leg_id,
            "request": request_id,
            "status": answer.status,
            "answer": ans_val,
        }),
    )?;
    write_inbox_answer(&clone_dir.join("inbox"), answer)?;
    Ok(())
}

/// Validate `result.json` according to `02-data-model.md` §9.2.
pub fn validate_result_json(
    result_path: &Path,
    expected_question: &str,
) -> std::result::Result<Value, String> {
    if !result_path.exists() {
        return Err("result.json: missing".to_string());
    }
    let raw =
        fs::read_to_string(result_path).map_err(|e| format!("result.json: unreadable ({e})"))?;
    let val: Value =
        serde_json::from_str(&raw).map_err(|e| format!("result.json: invalid JSON ({e})"))?;
    let Some(obj) = val.as_object() else {
        return Err("result.json: root must be JSON object".to_string());
    };
    if obj.get("v").and_then(Value::as_u64) != Some(1) {
        return Err("v: must be 1".to_string());
    }
    if obj.get("question").and_then(Value::as_str) != Some(expected_question) {
        return Err(format!("question: must equal '{expected_question}'"));
    }
    let answer = match obj.get("answer").and_then(Value::as_str) {
        Some(a @ ("decisive" | "partial" | "blocked")) => a,
        _ => return Err("answer: must be 'decisive', 'partial', or 'blocked'".to_string()),
    };
    match obj.get("summary").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() && s.chars().count() <= MAX_RESULT_SUMMARY_CHARS => {}
        Some(_) => {
            return Err(format!(
                "summary: must be non-empty and at most {MAX_RESULT_SUMMARY_CHARS} chars"
            ));
        }
        None => return Err("summary: missing".to_string()),
    }
    match obj.get("commit").and_then(Value::as_str) {
        Some(c) if !c.trim().is_empty() => {}
        _ => return Err("commit: missing".to_string()),
    }
    let evidence = obj
        .get("evidence")
        .and_then(Value::as_array)
        .ok_or_else(|| "evidence: must be an array".to_string())?;
    if answer == "decisive" && evidence.is_empty() {
        return Err("evidence: required when answer is 'decisive'".to_string());
    }
    let cards = obj
        .get("cards")
        .and_then(Value::as_array)
        .ok_or_else(|| "cards: must be an array".to_string())?;
    if cards.len() > 3 {
        return Err("cards: at most 3 cards allowed".to_string());
    }
    for (idx, card) in cards.iter().enumerate() {
        let Some(cobj) = card.as_object() else {
            return Err(format!("cards[{idx}]: must be an object"));
        };
        let origin = cobj.get("origin").and_then(Value::as_str).unwrap_or("");
        if !matches!(origin, "guessed" | "derived") {
            return Err(format!(
                "cards[{idx}].origin: must be 'guessed' or 'derived'"
            ));
        }
    }
    if !obj.get("surprises").is_some_and(Value::is_array) {
        return Err("surprises: must be an array".to_string());
    }
    if !obj.get("unfinished").is_some_and(Value::is_string) {
        return Err("unfinished: must be a string".to_string());
    }
    Ok(val)
}

fn write_inbox_answer(inbox_dir: &Path, answer: &FileDropAnswer) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(answer)?;
    write_inbox_file(inbox_dir, &format!("{}.json", answer.id), &bytes)?;
    Ok(())
}

fn move_to_bad(file_path: &Path, outbox_dir: &Path) -> Result<()> {
    let bad_dir = outbox_dir.join("bad");
    fs::create_dir_all(&bad_dir)?;
    let name = file_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "bad.json".to_string());
    let mut dst = bad_dir.join(&name);
    if dst.exists() {
        let ts = Utc::now().timestamp_millis();
        dst = bad_dir.join(format!("{ts}-{name}"));
    }
    fs::rename(file_path, dst)?;
    Ok(())
}

fn lookup_request(
    ledger: &Ledger,
    leg_id: &str,
    request_id: &str,
) -> Result<Option<(String, String, String)>> {
    ledger
        .connection()
        .query_row(
            "SELECT body_hash, status, answer FROM request WHERE leg = ?1 AND id = ?2",
            params![leg_id, request_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))
}

/// Count accepted `measure` requests and detect whether any measure request for `leg_id` is still in flight.
fn query_measure_allowance_state(ledger: &Ledger, leg_id: &str) -> Result<(u32, bool)> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT status, answer FROM request \
             WHERE leg = ?1 AND verb = 'measure' AND status IN ('queued', 'done')",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    let rows = stmt
        .query_map([leg_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    let mut accepted_count = 0u32;
    let mut has_in_flight = false;
    for row in rows {
        let (status, answer_json) =
            row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        accepted_count += 1;
        let is_final = serde_json::from_str::<Value>(&answer_json)
            .ok()
            .and_then(|v| v.get("final").and_then(Value::as_bool))
            .unwrap_or(status == "done");
        if status == "queued" || !is_final {
            has_in_flight = true;
        }
    }
    Ok((accepted_count, has_in_flight))
}

fn find_active_jobs_for_leg(ledger: &Ledger, leg_id: &str) -> Result<Vec<String>> {
    let mut jobs = Vec::new();

    // Check active jobs in the `job` table linked via `series.leg`.
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT j.id FROM job j JOIN series s ON s.id = j.series \
             WHERE s.leg = ?1 AND j.state IN ('queued','building','checking','ready','running') \
             ORDER BY j.created_at ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([leg_id], |r| r.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    for row in rows {
        jobs.push(row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?);
    }

    // Also include queued measure request jobs that haven't reached final outcome yet.
    let mut req_stmt = ledger
        .connection()
        .prepare(
            "SELECT answer FROM request WHERE leg = ?1 AND verb = 'measure' AND status = 'queued'",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let req_rows = req_stmt
        .query_map([leg_id], |r| r.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    for row in req_rows {
        let ans_json = row.map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        if let Ok(val) = serde_json::from_str::<Value>(&ans_json) {
            if let Some(job_id) = val.get("job").and_then(Value::as_str) {
                if !jobs.iter().any(|j| j == job_id) {
                    jobs.push(job_id.to_string());
                }
            }
        }
    }

    Ok(jobs)
}

fn resolve_commit_in_bare(source_git: &Path, commit: &str) -> Option<String> {
    if commit.is_empty() || commit.len() > 64 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let out = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(source_git)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{commit}^{{commit}}"),
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sha.is_empty() {
        None
    } else {
        Some(sha)
    }
}

fn evidence_exists_for_leg(
    ledger: &Ledger,
    evidence_id: &str,
    ctx: &LegFileDropContext,
) -> Result<bool> {
    let conn = ledger.connection();
    if let Some((class, sealed_to)) = conn
        .query_row(
            "SELECT class, sealed_to FROM claim WHERE id = ?1 AND withdrawn = 0 AND embargo IS NULL",
            [evidence_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
    {
        return Ok(ctx.can_see_class(&class, sealed_to.as_deref()));
    }

    // D35: every measurement (trial, verdict, series, job) is at least `private`,
    // and inherits `sealed` / `sealed_to` from its question if sealed.
    if !ctx.can_see_class("private", None) {
        return Ok(false);
    }

    let queries = [
        "SELECT COALESCE(q.class, 'private'), q.sealed_to \
         FROM trial t \
         JOIN job j ON j.id = t.job \
         JOIN series s ON s.id = j.series \
         LEFT JOIN question q ON q.id = s.question \
         WHERE t.id = ?1",
        "SELECT COALESCE(q.class, 'private'), q.sealed_to \
         FROM verdict v \
         JOIN series s ON s.id = v.series \
         LEFT JOIN question q ON q.id = s.question \
         WHERE v.id = ?1",
        "SELECT COALESCE(q.class, 'private'), q.sealed_to \
         FROM series s \
         LEFT JOIN question q ON q.id = s.question \
         WHERE s.id = ?1",
        "SELECT COALESCE(q.class, 'private'), q.sealed_to \
         FROM job j \
         JOIN series s ON s.id = j.series \
         LEFT JOIN question q ON q.id = s.question \
         WHERE j.id = ?1",
    ];
    for sql in queries {
        if let Some((class, sealed_to)) = conn
            .query_row(sql, [evidence_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        {
            let effective_class = if class == "open" {
                "private"
            } else {
                class.as_str()
            };
            return Ok(ctx.can_see_class(effective_class, sealed_to.as_deref()));
        }
    }
    Ok(false)
}
