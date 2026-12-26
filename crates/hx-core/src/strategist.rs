//! Strategic partner and owner loop core rules (D59–D64, M6-02, M6-04, M6-06, M6-07):
//! - Filtered read-only ledger snapshot export with clearance & secrets wall (D64, M6-04)
//! - Program-generated immutable hard ledger header for digests (D64, M6-04)
//! - Strict strategist notebook record-ID citation validator (D60, D64, M6-T04)
//! - Proposals (`propose` mode), capped direct filing (`file` mode), standard admission,
//!   and unsteered exploratory lane protection (D61, D62, M6-06, M6-07)
//! - Read-only chronological team feed (`hx feed` data layer, D63, M6-02)

use std::collections::BTreeSet;

use chrono::{DateTime, Duration, Utc};
use rusqlite::types::{FromSql, Value as SqlValue, ValueRef};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::canonical::to_canonical_json;
use crate::charter::{goal_for_series, load_charter, Charter, CharterState, StrategistMode};
use crate::error::{HxCoreError, Result};
use crate::ledger::{EventRecord, Ledger, VERDICT_GOAL_KEY};
use crate::privacy::{
    compute_derived_class, compute_vendor_clearance, effective_class_of_record, DispatchGate,
    PrivacyClass, RecordClass, VendorClearance,
};
use crate::routing::{upsert_routing_rule, validate_routing_rule, RouteFallback, RoutingRule};

/// Maximum strategist-filed questions allowed in any rolling 24-hour window in `file` mode (D61).
pub const FILE_MODE_MAX_PER_24H: usize = 4;

/// Maximum open/active questions allowed before `file` mode refuses new filings (D61).
pub const FILE_MODE_MAX_OPEN_QUEUE: usize = 6;

/// Default card allowance for questions filed or accepted from strategist proposals.
pub const DEFAULT_STRATEGIST_CARD_ALLOWANCE: i64 = 3;

/// Immutable header delimiters prepended by the program to every strategist digest (D64).
pub const HARD_HEADER_BEGIN: &str = "=== LEDGER TRUTH (PROGRAM-GENERATED; IMMUTABLE) ===";
pub const HARD_HEADER_END: &str = "=== END LEDGER TRUTH ===";

// ---------------------------------------------------------------------------
// Config helpers (off by default, M6-T01)
// ---------------------------------------------------------------------------

/// Returns `true` if the strategist is enabled for `goal_id`.
///
/// Off by default (D59, M6-T01): checks owner runtime override `state['strategist_enabled:<goal>']`
/// first, falling back to `charter.strategist.enabled` (which defaults to `false`).
pub fn is_strategist_enabled(ledger: &Ledger, goal_id: &str) -> Result<bool> {
    let (_state, charter, _, _) = load_charter(ledger, goal_id)?;
    let key = format!("strategist_enabled:{goal_id}");
    if let Some(val) = ledger.get_state(&key)? {
        if let Some(enabled) = val.get("value").and_then(Value::as_bool) {
            return Ok(enabled);
        }
        if let Some(enabled) = val.get("enabled").and_then(Value::as_bool) {
            return Ok(enabled);
        }
    }
    Ok(charter.strategist.enabled)
}

/// Returns the effective [`StrategistMode`] (`propose` or `file`) for `goal_id`.
///
/// Defaults to [`StrategistMode::Propose`] (Q21).
pub fn effective_strategist_mode(
    ledger: &Ledger,
    goal_id: &str,
    charter: &Charter,
) -> Result<StrategistMode> {
    let key = format!("strategist_mode:{goal_id}");
    if let Some(val) = ledger.get_state(&key)? {
        if let Some(mode_s) = val.get("value").and_then(Value::as_str) {
            return StrategistMode::parse(mode_s);
        }
        if let Some(mode_s) = val.get("mode").and_then(Value::as_str) {
            return StrategistMode::parse(mode_s);
        }
    }
    Ok(charter.strategist.mode)
}

/// Owner-only toggle for enabling/disabling the strategist on `goal_id`.
pub fn set_strategist_enabled(
    ledger: &mut Ledger,
    goal_id: &str,
    enabled: bool,
    by: &str,
) -> Result<EventRecord> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may enable or disable the strategist, got by='{by}' (D59)"
        )));
    }
    let (_state, _charter, _, _) = load_charter(ledger, goal_id)?;
    ledger.append(
        "control.changed",
        by,
        json!({
            "control": format!("strategist_enabled:{goal_id}"),
            "value": enabled,
        }),
    )
}

/// Owner-only switch for a goal's strategist authority mode (`propose` or `file`).
pub fn set_strategist_mode(
    ledger: &mut Ledger,
    goal_id: &str,
    mode: StrategistMode,
    by: &str,
) -> Result<EventRecord> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may change strategist mode, got by='{by}' (D61)"
        )));
    }
    let (_state, _charter, _, _) = load_charter(ledger, goal_id)?;
    ledger.append(
        "control.changed",
        by,
        json!({
            "control": format!("strategist_mode:{goal_id}"),
            "value": mode.as_str(),
        }),
    )
}

/// Returns `true` when the unsteered exploratory lane must be reserved (D62):
/// whenever the strategist is enabled and the fleet has two or more legs.
pub fn requires_unsteered_lane(fleet_size: usize, strategist_enabled: bool) -> bool {
    strategist_enabled && fleet_size >= 2
}

/// Returns `true` if `question_id` is marked on the unsteered exploratory lane (`unsteered = 1`).
pub fn is_question_unsteered(ledger: &Ledger, question_id: &str) -> Result<bool> {
    let val: Option<i64> = ledger
        .connection()
        .query_row(
            "SELECT unsteered FROM question WHERE id = ?1",
            [question_id],
            |r| r.get(0),
        )
        .optional()?;
    let flag = val.ok_or_else(|| HxCoreError::NotFound(format!("question '{question_id}'")))?;
    Ok(flag != 0)
}

// ---------------------------------------------------------------------------
// Hard ledger truth header (M6-04, D64, M6-T04)
// ---------------------------------------------------------------------------

/// Program-generated immutable truth summary prepended to every strategist digest
/// (`docs/spec/12-strategist-and-owner-loop.md` §8.2, M6-04, M6-T04).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardLedgerHeader {
    pub goal_id: String,
    pub confirmed_base: Option<String>,
    pub base_owner_confirmed: bool,
    pub provisional_pieces: usize,
    pub judge_id: Option<String>,
    pub judge_frozen: bool,
    pub freeze_reason: Option<String>,
    pub relation_state: String,
    pub relation_points: Option<i64>,
    pub audit_uses: i64,
    pub audit_uses_max: Option<i64>,
    pub strategist_share_used: f64,
    pub strategist_share_limit: f64,
}

impl HardLedgerHeader {
    /// Renders the immutable plain-text/Markdown header block prepended to strategist digests.
    pub fn render_markdown(&self) -> String {
        let base_str = match (&self.confirmed_base, self.base_owner_confirmed) {
            (Some(b), true) => format!("{b} (owner-confirmed)"),
            (Some(b), false) => b.clone(),
            (None, _) => "none".to_string(),
        };
        let freeze_str = match (&self.judge_frozen, &self.freeze_reason) {
            (true, Some(r)) => format!("true ({r})"),
            (true, None) => "true".to_string(),
            (false, _) => "false".to_string(),
        };
        let rel_str = match self.relation_points {
            Some(pts) => format!("{} ({pts} points)", self.relation_state),
            None => self.relation_state.clone(),
        };
        let audit_str = match self.audit_uses_max {
            Some(max) => format!("{}/{max}", self.audit_uses),
            None => format!("{}", self.audit_uses),
        };
        format!(
            "{HARD_HEADER_BEGIN}\n\
             goal: {}\n\
             confirmed_base: {base_str}\n\
             provisional_pieces: {}\n\
             frozen: {freeze_str}\n\
             relation: {rel_str}\n\
             audit_uses: {audit_str}\n\
             strategist_share: {:.4}/{:.4}\n\
             {HARD_HEADER_END}",
            self.goal_id,
            self.provisional_pieces,
            self.strategist_share_used,
            self.strategist_share_limit,
        )
    }
}

/// Builds the immutable [`HardLedgerHeader`] directly from SQLite view state for `goal_id`.
pub fn build_hard_ledger_header(ledger: &Ledger, goal_id: &str) -> Result<HardLedgerHeader> {
    let (_goal_state, charter, _, _) = load_charter(ledger, goal_id)?;
    let conn = ledger.connection();
    let multi_goal = is_multi_goal_ledger(conn)?;

    let mut confirmed_base = None;
    let mut base_owner_confirmed = false;
    {
        let mut stmt = conn.prepare(
            "SELECT id, owner_confirmed, verdict FROM base ORDER BY since DESC, id DESC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let oc: i64 = r.get(1)?;
            let verdict_opt: Option<String> = r.get(2)?;
            if base_belongs_to_goal(conn, &id, verdict_opt.as_deref(), goal_id, multi_goal)? {
                confirmed_base = Some(id);
                base_owner_confirmed = oc != 0;
                break;
            }
        }
    }

    let mut provisional_pieces: usize = 0;
    {
        let mut stmt =
            conn.prepare("SELECT question, verdict, base FROM piece WHERE state = 'provisional'")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let q_opt: Option<String> = r.get(0)?;
            let v_opt: Option<String> = r.get(1)?;
            let b_opt: Option<String> = r.get(2)?;
            if piece_belongs_to_goal(
                conn,
                q_opt.as_deref(),
                v_opt.as_deref(),
                b_opt.as_deref(),
                goal_id,
                multi_goal,
            )? {
                provisional_pieces += 1;
            }
        }
    }

    let judge_row: Option<(String, i64, Option<i64>)> = conn
        .query_row(
            "SELECT id, audit_uses, audit_uses_max FROM judge \
             WHERE goal = ?1 \
             ORDER BY CASE WHEN state = 'locked' THEN 0 ELSE 1 END, version DESC LIMIT 1",
            [goal_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (judge_id, audit_uses, audit_uses_max) = match judge_row {
        Some((jid, uses, max)) => (Some(jid), uses, max),
        None => (None, 0, None),
    };

    // Check judge-specific freeze first, then evaluator-level freeze scoped to this goal's
    // evaluators (or global evaluator freeze when no per-goal evaluator mapping exists).
    let mut judge_frozen = false;
    let mut freeze_reason = None;
    if let Some(ref jid) = judge_id {
        if let Some(val) = ledger.get_state(&format!("freeze:judge:{jid}"))? {
            if val.get("frozen").and_then(Value::as_bool) == Some(true) {
                judge_frozen = true;
                freeze_reason = val
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
            }
        }
    }
    if !judge_frozen {
        let mut stmt = conn.prepare(
            "SELECT key, value FROM state \
             WHERE key LIKE 'freeze:%' AND key NOT LIKE 'freeze:judge:%' \
             ORDER BY since DESC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let key: String = r.get(0)?;
            let raw: String = r.get(1)?;
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                if let Some(fg) = val.get("goal").and_then(Value::as_str) {
                    if fg != goal_id {
                        continue;
                    }
                }
                if let Some(eval_id) = key.strip_prefix("freeze:") {
                    if !evaluator_applies_to_goal(conn, eval_id, goal_id)? {
                        continue;
                    }
                }
                if val.get("frozen").and_then(Value::as_bool) == Some(true) {
                    judge_frozen = true;
                    freeze_reason = val
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    break;
                }
            }
        }
    }

    let mut relation_state = "none".to_string();
    let mut relation_points = None;
    {
        let mut stmt = conn.prepare(
            "SELECT state, points, conditions, series, lineage FROM calibration \
             WHERE kind = 'relation' ORDER BY at DESC, id DESC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let st_opt: Option<String> = r.get(0)?;
            let pts: Option<i64> = r.get(1)?;
            let cond_opt: Option<String> = r.get(2)?;
            let series_json: String = r.get(3)?;
            let lineage: String = r.get(4)?;
            if calibration_belongs_to_goal(
                conn,
                cond_opt.as_deref(),
                &series_json,
                &lineage,
                goal_id,
                multi_goal,
            )? {
                relation_state = st_opt.unwrap_or_else(|| "unproven".to_string());
                relation_points = pts;
                break;
            }
        }
    }

    let strategist_share_used = ledger
        .get_state(&format!("strategist_budget:{goal_id}"))?
        .and_then(|v| v.get("used").and_then(Value::as_f64))
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);

    Ok(HardLedgerHeader {
        goal_id: goal_id.to_string(),
        confirmed_base,
        base_owner_confirmed,
        provisional_pieces,
        judge_id,
        judge_frozen,
        freeze_reason,
        relation_state,
        relation_points,
        audit_uses,
        audit_uses_max,
        strategist_share_used,
        strategist_share_limit: charter.budget.effective_strategist_share(),
    })
}

fn is_multi_goal_ledger(conn: &rusqlite::Connection) -> Result<bool> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM goal", [], |r| r.get(0))?;
    Ok(count > 1)
}

/// The goal of a verdict: the `goal` it carries, else that of its series, else that of the judge its
/// lock names. Two judges made from one pack share a lock hash: when they serve different goals, an
/// old verdict that names no goal belongs to neither.
pub(crate) fn goal_for_verdict(
    conn: &rusqlite::Connection,
    verdict_id: &str,
) -> Result<Option<String>> {
    let row: Option<(Option<String>, String, String)> = conn
        .query_row(
            "SELECT json_extract(st.value, '$'), v.series, v.judge_lock \
             FROM verdict v \
             LEFT JOIN state st ON st.key = ?2 || v.id \
             WHERE v.id = ?1",
            [verdict_id, VERDICT_GOAL_KEY],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((own_goal, series, judge_lock)) = row else {
        return Ok(None);
    };
    if own_goal.is_some() {
        return Ok(own_goal);
    }
    if let Some(goal) = goal_for_series(conn, &series)? {
        return Ok(Some(goal));
    }
    goal_for_lock(conn, &judge_lock)
}

/// The goal of the judge that `judge_lock` names, when only one goal has such a judge.
fn goal_for_lock(conn: &rusqlite::Connection, judge_lock: &str) -> Result<Option<String>> {
    let mut stmt = conn.prepare("SELECT DISTINCT goal FROM judge WHERE lock_hash = ?1 LIMIT 2")?;
    let mut goals: Vec<String> = stmt
        .query_map([judge_lock], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(if goals.len() == 1 { goals.pop() } else { None })
}

fn base_belongs_to_goal(
    conn: &rusqlite::Connection,
    base_id: &str,
    verdict_opt: Option<&str>,
    goal_id: &str,
    multi_goal: bool,
) -> Result<bool> {
    if let Some(vid) = verdict_opt {
        if let Some(vg) = goal_for_verdict(conn, vid)? {
            return Ok(vg == goal_id);
        }
    }
    let has_matching_q: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM question WHERE base = ?1 AND goal = ?2)",
        rusqlite::params![base_id, goal_id],
        |r| r.get(0),
    )?;
    if has_matching_q != 0 {
        return Ok(true);
    }
    let has_other_q: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM question WHERE base = ?1 AND goal IS NOT NULL AND goal <> ?2)",
        rusqlite::params![base_id, goal_id],
        |r| r.get(0),
    )?;
    if has_other_q != 0 {
        return Ok(false);
    }
    Ok(!multi_goal)
}

fn piece_belongs_to_goal(
    conn: &rusqlite::Connection,
    question_opt: Option<&str>,
    verdict_opt: Option<&str>,
    base_opt: Option<&str>,
    goal_id: &str,
    multi_goal: bool,
) -> Result<bool> {
    if let Some(qid) = question_opt {
        let qg: Option<String> = conn
            .query_row("SELECT goal FROM question WHERE id = ?1", [qid], |r| {
                r.get(0)
            })
            .optional()?
            .flatten();
        if let Some(g) = qg {
            return Ok(g == goal_id);
        }
    }
    if let Some(vid) = verdict_opt {
        if let Some(vg) = goal_for_verdict(conn, vid)? {
            return Ok(vg == goal_id);
        }
    }
    if let Some(bid) = base_opt {
        let b_verdict: Option<String> = conn
            .query_row("SELECT verdict FROM base WHERE id = ?1", [bid], |r| {
                r.get(0)
            })
            .optional()?
            .flatten();
        return base_belongs_to_goal(conn, bid, b_verdict.as_deref(), goal_id, multi_goal);
    }
    Ok(!multi_goal)
}

fn evaluator_applies_to_goal(
    conn: &rusqlite::Connection,
    eval_id: &str,
    goal_id: &str,
) -> Result<bool> {
    // If jobs on this evaluator are exclusively linked to other goals, do not bleed freeze across goals.
    let has_own_job: i64 = conn.query_row(
        "SELECT EXISTS(\
            SELECT 1 FROM job j \
            JOIN series s ON j.series = s.id \
            JOIN question q ON s.question = q.id \
            WHERE j.evaluator_id = ?1 AND q.goal = ?2\
         )",
        rusqlite::params![eval_id, goal_id],
        |r| r.get(0),
    )?;
    if has_own_job != 0 {
        return Ok(true);
    }
    let has_other_job: i64 = conn.query_row(
        "SELECT EXISTS(\
            SELECT 1 FROM job j \
            JOIN series s ON j.series = s.id \
            JOIN question q ON s.question = q.id \
            WHERE j.evaluator_id = ?1 AND q.goal IS NOT NULL AND q.goal <> ?2\
         )",
        rusqlite::params![eval_id, goal_id],
        |r| r.get(0),
    )?;
    Ok(has_other_job == 0)
}

fn calibration_belongs_to_goal(
    conn: &rusqlite::Connection,
    conditions_opt: Option<&str>,
    series_json: &str,
    lineage: &str,
    goal_id: &str,
    multi_goal: bool,
) -> Result<bool> {
    if let Some(cond_raw) = conditions_opt {
        if let Ok(val) = serde_json::from_str::<Value>(cond_raw) {
            if let Some(cg) = val.get("goal").and_then(Value::as_str) {
                return Ok(cg == goal_id);
            }
        }
    }
    let series_ids: Vec<String> = serde_json::from_str(series_json).unwrap_or_default();
    if !series_ids.is_empty() {
        let mut saw_other = false;
        for sid in &series_ids {
            let lock: Option<String> = conn
                .query_row("SELECT judge_lock FROM series WHERE id = ?1", [sid], |r| {
                    r.get(0)
                })
                .optional()?;
            let resolved = match (goal_for_series(conn, sid)?, lock) {
                (None, Some(lock)) => goal_for_lock(conn, &lock)?,
                (goal, _) => goal,
            };
            if let Some(g) = resolved {
                if g == goal_id {
                    return Ok(true);
                }
                saw_other = true;
            }
        }
        if saw_other {
            return Ok(false);
        }
    }

    if !lineage.is_empty() {
        let mut stmt = conn.prepare("SELECT id, verdict FROM base WHERE lineage = ?1")?;
        let mut rows = stmt.query([lineage])?;
        let mut saw_base = false;
        while let Some(r) = rows.next()? {
            saw_base = true;
            let bid: String = r.get(0)?;
            let bv: Option<String> = r.get(1)?;
            if base_belongs_to_goal(conn, &bid, bv.as_deref(), goal_id, multi_goal)? {
                return Ok(true);
            }
        }
        if saw_base {
            return Ok(false);
        }
    }

    Ok(!multi_goal)
}

fn claim_belongs_to_goal(
    conn: &rusqlite::Connection,
    q_goal_opt: Option<&str>,
    verdict_opt: Option<&str>,
    judge_opt: Option<&str>,
    base_opt: Option<&str>,
    goal_id: &str,
    multi_goal: bool,
) -> Result<bool> {
    if let Some(qg) = q_goal_opt {
        return Ok(qg == goal_id);
    }
    if let Some(vid) = verdict_opt {
        if let Some(vg) = goal_for_verdict(conn, vid)? {
            return Ok(vg == goal_id);
        }
    }
    if let Some(jid) = judge_opt {
        let jg: Option<String> = conn
            .query_row("SELECT goal FROM judge WHERE id = ?1", [jid], |r| r.get(0))
            .optional()?;
        if let Some(g) = jg {
            return Ok(g == goal_id);
        }
    }
    if let Some(bid) = base_opt {
        let bv: Option<String> = conn
            .query_row("SELECT verdict FROM base WHERE id = ?1", [bid], |r| {
                r.get(0)
            })
            .optional()?
            .flatten();
        return base_belongs_to_goal(conn, bid, bv.as_deref(), goal_id, multi_goal);
    }
    Ok(!multi_goal)
}

/// Prepends the freshly generated, immutable [`HardLedgerHeader`] to a strategist digest body.
///
/// Any strategist attempt to forge a header block inside `digest_body` is stripped before
/// prepending the authentic ledger header (D64, M6-T04).
pub fn prepend_hard_ledger_header(
    ledger: &Ledger,
    goal_id: &str,
    digest_body: &str,
) -> Result<String> {
    let header = build_hard_ledger_header(ledger, goal_id)?;
    let cleaned = strip_forged_header_blocks(digest_body);
    Ok(format!(
        "{}\n\n{}",
        header.render_markdown(),
        cleaned.trim_start()
    ))
}

/// Strips any forged `HARD_HEADER_BEGIN` .. `HARD_HEADER_END` blocks from a strategist digest body
/// so that forged header lines cannot masquerade as ledger truth or pollute citation checks.
pub fn strip_forged_header_blocks(body: &str) -> String {
    let mut out = Vec::new();
    let mut inside_forged = false;
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed == HARD_HEADER_BEGIN {
            inside_forged = true;
            continue;
        }
        if trimmed == HARD_HEADER_END {
            inside_forged = false;
            continue;
        }
        if !inside_forged {
            out.push(line);
        }
    }
    out.join("\n")
}

// ---------------------------------------------------------------------------
// Filtered read-only ledger snapshot export (M6-04, D64, M6-T09)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotBase {
    pub id: String,
    pub commit_hash: String,
    pub origin: String,
    pub lineage: String,
    pub parent: Option<String>,
    pub pieces: Vec<String>,
    pub verdict: Option<String>,
    pub class: String,
    pub owner_confirmed: bool,
    pub audit_status: Option<String>,
    pub since: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotVerdict {
    pub id: String,
    pub series: String,
    pub question: Option<String>,
    pub leg: Option<String>,
    pub unsteered: bool,
    pub outcome: String,
    pub mean: f64,
    pub se: f64,
    pub jobs_used: i64,
    pub origin: String,
    pub rung: Option<String>,
    pub tripwire: Option<String>,
    pub mechanism_unknown: bool,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotClaim {
    pub id: String,
    pub kind: String,
    pub statement: String,
    pub origin: String,
    pub base: Option<String>,
    pub scope: Option<String>,
    pub topics: Vec<String>,
    pub class: String,
    pub stale: bool,
    pub value: Option<f64>,
    pub se: Option<f64>,
    pub jobs: Option<i64>,
    pub pool: Option<String>,
    pub form: Option<String>,
    pub killed_by: Option<String>,
    pub verdict: Option<String>,
    pub mechanism: Option<String>,
    pub count_behind: Option<String>,
    pub cheapest_test: Option<String>,
    pub judge: Option<String>,
    pub stage: Option<String>,
    pub direction: Option<String>,
    pub added_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotLegOutcome {
    pub leg_id: String,
    pub question: String,
    pub unsteered: bool,
    pub family: String,
    pub state: String,
    pub end_class: Option<String>,
    pub commit_hash: Option<String>,
    pub answer: String,
    pub summary: String,
    pub evidence: Vec<String>,
    pub cards: Vec<Value>,
    pub surprises: Vec<String>,
    pub unfinished: String,
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotObservation {
    pub id: String,
    pub metric: String,
    pub value: f64,
    pub source: String,
    pub action: Option<String>,
    pub horizon_s: Option<i64>,
    pub unexplained: bool,
    pub read_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotRelation {
    pub id: String,
    pub kind: String,
    pub lineage: String,
    pub from_metric: Option<String>,
    pub to_metric: Option<String>,
    pub slope: Option<f64>,
    pub intercept: Option<f64>,
    pub residual: Option<f64>,
    pub points: Option<i64>,
    pub state: Option<String>,
    pub offset_value: f64,
    pub error: f64,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotQuestion {
    pub id: String,
    pub kind: String,
    pub statement: String,
    pub pool: Option<String>,
    pub price: Option<String>,
    pub target: Option<f64>,
    pub class: String,
    pub state: String,
    pub origin: String,
    pub unsteered: bool,
    pub base: Option<String>,
    pub pinned: bool,
    pub failures: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotProposal {
    pub id: String,
    pub goal: String,
    pub run: Option<String>,
    pub action: String,
    pub state: String,
    pub payload: Value,
    pub question: Option<String>,
    pub reason: Option<String>,
    pub created_at: String,
    pub changed_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotNotebook {
    pub id: String,
    pub run: String,
    pub hash: String,
    pub text: String,
}

/// Read-only filtered ledger snapshot exported to a strategist session (D64, M6-04, M6-T09).
///
/// Strictly excludes: held audit, owner ratings outside `fit`, held seeds, exploits,
/// raw vendor streams, embargoed cards/trials, and debrief transcripts (Q23 default).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategistLedgerSnapshot {
    pub goal_id: String,
    pub goal_state: String,
    pub goal_class: String,
    pub provider: String,
    pub family: String,
    pub web_search_disabled: bool,
    pub vendor_feedback_disabled: bool,
    pub hard_header: HardLedgerHeader,
    pub charter: Value,
    pub bases: Vec<SnapshotBase>,
    pub verdicts: Vec<SnapshotVerdict>,
    pub claims: Vec<SnapshotClaim>,
    pub leg_outcomes: Vec<SnapshotLegOutcome>,
    pub observations: Vec<SnapshotObservation>,
    pub relations: Vec<SnapshotRelation>,
    pub open_questions: Vec<SnapshotQuestion>,
    pub proposals: Vec<SnapshotProposal>,
    pub latest_notebook: Option<SnapshotNotebook>,
}

impl StrategistLedgerSnapshot {
    /// Serializes this snapshot to canonical JSON string (useful for disk export & canary scans).
    pub fn to_canonical_json(&self) -> Result<String> {
        let val = serde_json::to_value(self)?;
        to_canonical_json(&val)
    }
}

/// Exports a read-only filtered ledger snapshot for the strategist on `goal_id` (M6-04, D64, M6-T09).
///
/// Enforces:
/// - **Clearance (D36/D64):** refuses any provider whose clearance is below the goal's privacy class
///   (e.g. `open`-only Google on a `private` goal) with reason `class`.
/// - **Private flags (D-13/D36):** sets `web_search_disabled` and `vendor_feedback_disabled` on `private` goals.
/// - **Secrets wall (S2/D64/Q23):** strictly omits held audit, owner ratings, held seeds, exploits,
///   raw vendor streams, embargoed cards/trials/leg results, sealed records of other families, and
///   debrief transcripts.
/// - **Unsteered lane visibility (D62):** includes completed, unembargoed unsteered-lane verdicts
///   and leg surprises so unexpected discoveries reach the strategist.
pub fn export_filtered_ledger_for_strategist(
    ledger: &Ledger,
    goal_id: &str,
    provider_clearance: &VendorClearance,
) -> Result<StrategistLedgerSnapshot> {
    let (goal_state, charter, _, _) = load_charter(ledger, goal_id)?;
    let goal_class = PrivacyClass::parse(&charter.goal.class)?;

    if provider_clearance.clearance < goal_class {
        return Err(HxCoreError::Epistemic(format!(
            "class: provider '{}' (clearance '{}') is not cleared for goal '{}' (class '{}') (D64)",
            provider_clearance.provider,
            provider_clearance.clearance.as_str(),
            goal_id,
            goal_class.as_str()
        )));
    }

    let web_search_disabled =
        goal_class >= PrivacyClass::Private || provider_clearance.web_search_disabled_required;
    let vendor_feedback_disabled = goal_class >= PrivacyClass::Private;
    let hard_header = build_hard_ledger_header(ledger, goal_id)?;
    let charter_val = serde_json::to_value(&charter)?;
    let conn = ledger.connection();
    let multi_goal = is_multi_goal_ledger(conn)?;

    // 1. Bases scoped to `goal_id` and visible to clearance.
    let mut bases = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, commit_hash, origin, lineage, parent, pieces, verdict, class, \
                    owner_confirmed, audit, since \
             FROM base ORDER BY since ASC, id ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let bid: String = r.get(0)?;
            let verdict_opt: Option<String> = r.get(6)?;
            if !base_belongs_to_goal(conn, &bid, verdict_opt.as_deref(), goal_id, multi_goal)? {
                continue;
            }
            let cls_s: String = r.get(7)?;
            let rc = RecordClass::from_parts(Some(&cls_s), None)?;
            if !provider_clearance.allows_record(&rc) {
                continue;
            }
            let pieces_raw: String = r.get(5)?;
            let pieces: Vec<String> = serde_json::from_str(&pieces_raw).unwrap_or_default();
            bases.push(SnapshotBase {
                id: bid,
                commit_hash: r.get(1)?,
                origin: r.get(2)?,
                lineage: r.get(3)?,
                parent: r.get(4)?,
                pieces,
                verdict: verdict_opt,
                class: cls_s,
                owner_confirmed: r.get::<_, i64>(8)? != 0,
                audit_status: r.get(9)?,
                since: r.get(10)?,
            });
        }
    }

    // 2. Decisive verdicts visible to clearance (NEVER exploit series, NEVER `continue`,
    //    NEVER `break` legs; scoped to `goal_id`; respects D35 & sealed_to).
    let mut verdicts = Vec::new();
    if provider_clearance.clearance >= PrivacyClass::Private {
        let mut stmt = conn.prepare(
            "SELECT v.id, v.series, s.question, s.leg, COALESCE(q.unsteered, 0), \
                    v.outcome, v.mean, v.se, v.jobs_used, v.origin, v.rung, \
                    v.tripwire, v.mechanism_unknown, v.at, \
                    q.class, q.sealed_to \
             FROM verdict v \
             JOIN series s ON v.series = s.id \
             LEFT JOIN question q ON s.question = q.id \
             WHERE s.use <> 'exploit' \
               AND v.outcome <> 'continue' \
               AND COALESCE(q.kind, '') <> 'break' \
             ORDER BY v.at ASC, v.id ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let vid: String = r.get(0)?;
            let resolved_goal = goal_for_verdict(conn, &vid)?;
            match resolved_goal.as_deref() {
                Some(g) if g != goal_id => continue,
                None if multi_goal => continue,
                _ => {}
            }
            let q_cls: Option<String> = r.get(14)?;
            let q_sealed: Option<String> = r.get(15)?;
            let rc = RecordClass::from_parts(q_cls.as_deref(), q_sealed.as_deref())?
                .strictest(&RecordClass::Private)?;
            if !provider_clearance.allows_record(&rc) {
                continue;
            }
            verdicts.push(SnapshotVerdict {
                id: vid,
                series: r.get(1)?,
                question: r.get(2)?,
                leg: r.get(3)?,
                unsteered: r.get::<_, i64>(4)? != 0,
                outcome: r.get(5)?,
                mean: r.get(6)?,
                se: r.get(7)?,
                jobs_used: r.get(8)?,
                origin: r.get(9)?,
                rung: r.get(10)?,
                tripwire: r.get(11)?,
                mechanism_unknown: r.get::<_, i64>(12)? != 0,
                at: r.get(13)?,
            });
        }
    }

    // 3. Unembargoed, non-withdrawn claims scoped to `goal_id` and visible to clearance.
    let mut claims = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT c.id, c.kind, c.statement, c.origin, c.base, c.scope, c.topics, \
                    c.class, c.sealed_to, c.stale, c.value, c.se, c.jobs, c.pool, \
                    c.form, c.killed_by, c.verdict, c.mechanism, c.count_behind, \
                    c.cheapest_test, c.judge, c.stage, c.direction, c.added_at, \
                    q.goal \
             FROM claim c \
             LEFT JOIN leg l ON c.leg = l.id \
             LEFT JOIN question q ON l.question = q.id \
             WHERE c.withdrawn = 0 AND c.embargo IS NULL \
             ORDER BY c.added_at ASC, c.id ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let q_goal: Option<String> = r.get(24)?;
            let base_opt: Option<String> = r.get(4)?;
            let verdict_opt: Option<String> = r.get(16)?;
            let judge_opt: Option<String> = r.get(20)?;
            if !claim_belongs_to_goal(
                conn,
                q_goal.as_deref(),
                verdict_opt.as_deref(),
                judge_opt.as_deref(),
                base_opt.as_deref(),
                goal_id,
                multi_goal,
            )? {
                continue;
            }
            let origin: String = r.get(3)?;
            let cls_s: String = r.get(7)?;
            let sealed_to: Option<String> = r.get(8)?;
            let rc = RecordClass::from_parts(Some(&cls_s), sealed_to.as_deref())?;
            if origin == "measured"
                && (rc == RecordClass::Open || provider_clearance.clearance < PrivacyClass::Private)
            {
                continue;
            }
            if !provider_clearance.allows_record(&rc) {
                continue;
            }
            let topics_raw: String = r.get(6)?;
            let topics: Vec<String> = serde_json::from_str(&topics_raw).unwrap_or_default();
            claims.push(SnapshotClaim {
                id: r.get(0)?,
                kind: r.get(1)?,
                statement: r.get(2)?,
                origin,
                base: base_opt,
                scope: r.get(5)?,
                topics,
                class: cls_s,
                stale: r.get::<_, i64>(9)? != 0,
                value: r.get(10)?,
                se: r.get(11)?,
                jobs: r.get(12)?,
                pool: r.get(13)?,
                form: r.get(14)?,
                killed_by: r.get(15)?,
                verdict: verdict_opt,
                mechanism: r.get(17)?,
                count_behind: r.get(18)?,
                cheapest_test: r.get(19)?,
                judge: judge_opt,
                stage: r.get(21)?,
                direction: r.get(22)?,
                added_at: r.get(23)?,
            });
        }
    }

    // 4. Finished, UNEMBARGOED leg outcomes (including unsteered lane outcomes and surprises!).
    // Strictly never reads raw_hash, stream_hash, or debrief transcripts!
    let mut leg_outcomes = Vec::new();
    {
        let embargo = EmbargoedLegs::load(conn)?;
        let mut stmt = conn.prepare(
            "SELECT l.id, l.question, q.unsteered, l.family, l.state, l.end_class, \
                    l.commit_hash, l.result_hash, l.ended_at, q.class, q.sealed_to, q.goal, q.kind \
             FROM leg l \
             JOIN question q ON l.question = q.id \
             WHERE l.purpose = 'work' AND l.state = 'closed' AND l.result_hash IS NOT NULL \
             ORDER BY l.ended_at ASC, l.id ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let leg_id: String = r.get(0)?;
            let q_id: String = r.get(1)?;
            let unsteered: bool = r.get::<_, i64>(2)? != 0;
            let family: String = r.get(3)?;
            let state: String = r.get(4)?;
            let end_class: Option<String> = r.get(5)?;
            let commit_hash: Option<String> = r.get(6)?;
            let result_hash: String = r.get(7)?;
            let ended_at: Option<String> = r.get(8)?;
            let q_cls: String = r.get(9)?;
            let q_sealed: Option<String> = r.get(10)?;
            let q_goal: Option<String> = r.get(11)?;
            let q_kind: String = r.get(12)?;

            // Exclude break-leg exploit outcomes (S2).
            if q_kind == "break" {
                continue;
            }
            match q_goal.as_deref() {
                Some(qg) if qg != goal_id => continue,
                None if multi_goal => continue,
                _ => {}
            }
            let rc = RecordClass::from_parts(Some(&q_cls), q_sealed.as_deref())?;
            if !provider_clearance.allows_record(&rc) {
                continue;
            }
            if embargo.covers(&leg_id, Some(&q_id)) {
                continue;
            }
            let Ok(bytes) = ledger.read_blob(&result_hash) else {
                continue;
            };
            let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let answer = val
                .get("answer")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let summary = val
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let evidence = val
                .get("evidence")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let cards = val
                .get("cards")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let surprises = val
                .get("surprises")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let unfinished = val
                .get("unfinished")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();

            leg_outcomes.push(SnapshotLegOutcome {
                leg_id,
                question: q_id,
                unsteered,
                family,
                state,
                end_class,
                commit_hash,
                answer,
                summary,
                evidence,
                cards,
                surprises,
                unfinished,
                ended_at,
            });
        }
    }

    // 5. Observations (classified `Private`; gated on Private clearance and scoped to `goal_id`).
    let mut observations = Vec::new();
    if provider_clearance.clearance >= PrivacyClass::Private {
        let mut stmt = conn.prepare(
            "SELECT o.id, o.metric, o.value, o.source, o.action, o.horizon_s, \
                    o.unexplained, o.read_at, a.goal \
             FROM observation o \
             LEFT JOIN action a ON o.action = a.id \
             ORDER BY o.read_at ASC, o.id ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let a_goal: Option<String> = r.get(8)?;
            let a_goal_clean = a_goal.as_deref().map(str::trim).filter(|s| !s.is_empty());
            match a_goal_clean {
                Some(ag) if ag != goal_id => continue,
                None if multi_goal => continue,
                _ => {}
            }
            observations.push(SnapshotObservation {
                id: r.get(0)?,
                metric: r.get(1)?,
                value: r.get(2)?,
                source: r.get(3)?,
                action: r.get(4)?,
                horizon_s: r.get(5)?,
                unexplained: r.get::<_, i64>(6)? != 0,
                read_at: r.get(7)?,
            });
        }
    }

    // 6. Relations & calibrations (gated on Private clearance and scoped to `goal_id`).
    let mut relations = Vec::new();
    if provider_clearance.clearance >= PrivacyClass::Private {
        let mut stmt = conn.prepare(
            "SELECT id, kind, lineage, from_metric, to_metric, slope, intercept, \
                    residual, points, state, offset_value, error, at, conditions, series \
             FROM calibration ORDER BY at ASC, id ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let lineage: String = r.get(2)?;
            let cond_opt: Option<String> = r.get(13)?;
            let series_json: String = r.get(14)?;
            if !calibration_belongs_to_goal(
                conn,
                cond_opt.as_deref(),
                &series_json,
                &lineage,
                goal_id,
                multi_goal,
            )? {
                continue;
            }
            relations.push(SnapshotRelation {
                id: r.get(0)?,
                kind: r.get(1)?,
                lineage,
                from_metric: r.get(3)?,
                to_metric: r.get(4)?,
                slope: r.get(5)?,
                intercept: r.get(6)?,
                residual: r.get(7)?,
                points: r.get(8)?,
                state: r.get(9)?,
                offset_value: r.get(10)?,
                error: r.get(11)?,
                at: r.get(12)?,
            });
        }
    }

    // 7. Open/active/waiting/blocked questions scoped to `goal_id` and visible to clearance.
    let mut open_questions = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, kind, statement, pool, price, target, class, sealed_to, \
                    state, origin, unsteered, base, pinned, failures, created_at, goal \
             FROM question \
             WHERE state IN ('open','active','waiting','blocked') \
             ORDER BY pinned DESC, created_at ASC, id ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let q_goal: Option<String> = r.get(15)?;
            match q_goal.as_deref() {
                Some(qg) if qg != goal_id => continue,
                None if multi_goal => continue,
                _ => {}
            }
            let cls_s: String = r.get(6)?;
            let sealed_to: Option<String> = r.get(7)?;
            let rc = RecordClass::from_parts(Some(&cls_s), sealed_to.as_deref())?;
            if !provider_clearance.allows_record(&rc) {
                continue;
            }
            open_questions.push(SnapshotQuestion {
                id: r.get(0)?,
                kind: r.get(1)?,
                statement: r.get(2)?,
                pool: r.get(3)?,
                price: r.get(4)?,
                target: r.get(5)?,
                class: cls_s,
                state: r.get(8)?,
                origin: r.get(9)?,
                unsteered: r.get::<_, i64>(10)? != 0,
                base: r.get(11)?,
                pinned: r.get::<_, i64>(12)? != 0,
                failures: r.get(13)?,
                created_at: r.get(14)?,
            });
        }
    }

    // 8. Proposals for this goal.
    let proposals = list_proposals(ledger, Some(goal_id), None)?
        .into_iter()
        .map(|p| SnapshotProposal {
            id: p.id,
            goal: p.goal,
            run: p.run,
            action: p.action,
            state: p.state,
            payload: p.payload,
            question: p.question,
            reason: p.reason,
            created_at: p.created_at,
            changed_at: p.changed_at,
        })
        .collect();

    // 9. Latest valid notebook for this goal — validated against current `provider_clearance`
    //    so switching providers never leaks prior `Sealed(prev_family)` or higher-class citations.
    let latest_notebook = match load_latest_notebook(ledger, goal_id)? {
        Some(nb)
            if validate_strategist_notebook_with_clearance(
                ledger,
                &nb.text,
                Some(provider_clearance),
            )
            .is_ok() =>
        {
            Some(nb)
        }
        _ => None,
    };

    Ok(StrategistLedgerSnapshot {
        goal_id: goal_id.to_string(),
        goal_state: goal_state.as_str().to_string(),
        goal_class: charter.goal.class,
        provider: provider_clearance.provider.clone(),
        family: provider_clearance.family.clone(),
        web_search_disabled,
        vendor_feedback_disabled,
        hard_header,
        charter: charter_val,
        bases,
        verdicts,
        claims,
        leg_outcomes,
        observations,
        relations,
        open_questions,
        proposals,
        latest_notebook,
    })
}

fn load_latest_notebook(ledger: &Ledger, goal_id: &str) -> Result<Option<SnapshotNotebook>> {
    let Some(val) = ledger.get_state(&format!("strategist_note:{goal_id}"))? else {
        return Ok(None);
    };
    let Some(id) = val.get("id").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Some(run) = val.get("run").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Some(hash) = val.get("notebook").and_then(Value::as_str) else {
        return Ok(None);
    };
    let bytes = ledger.read_blob(hash)?;
    let text = String::from_utf8(bytes).map_err(|e| HxCoreError::BlobIntegrity {
        hash: hash.to_string(),
        message: format!("strategist notebook blob is not valid UTF-8: {e}"),
    })?;
    Ok(Some(SnapshotNotebook {
        id: id.to_string(),
        run: run.to_string(),
        hash: hash.to_string(),
        text,
    }))
}

/// The legs whose cards and measurements may not be read yet, looked up once for all of them:
/// - any claim authored by the leg has `embargo IS NOT NULL`, OR
/// - the leg opened a series that has no decisive verdict (`outcome <> 'continue'`) AND
///   its question is not yet `closed`.
pub struct EmbargoedLegs {
    marked: BTreeSet<String>,
    undecided: BTreeSet<String>,
    closed_questions: BTreeSet<String>,
}

impl EmbargoedLegs {
    pub fn load(conn: &Connection) -> Result<Self> {
        let set = |sql: &str| -> rusqlite::Result<BTreeSet<String>> {
            conn.prepare(sql)?.query_map([], |r| r.get(0))?.collect()
        };
        Ok(Self {
            marked: set("SELECT DISTINCT leg FROM claim \
                 WHERE leg IS NOT NULL AND embargo IS NOT NULL AND withdrawn = 0")?,
            undecided: set(
                "SELECT DISTINCT s.leg FROM series s WHERE s.leg IS NOT NULL AND NOT EXISTS \
                 (SELECT 1 FROM verdict v WHERE v.series = s.id AND v.outcome <> 'continue')",
            )?,
            closed_questions: set("SELECT id FROM question WHERE state = 'closed'")?,
        })
    }

    pub fn covers(&self, leg: &str, question: Option<&str>) -> bool {
        self.marked.contains(leg)
            || question
                .is_some_and(|q| self.undecided.contains(leg) && !self.closed_questions.contains(q))
    }
}

// ---------------------------------------------------------------------------
// Strategist notebook citation validator (D60, D64, M6-T04)
// ---------------------------------------------------------------------------

/// Strictly validates that EVERY numeric figure in a strategist notebook resolves to an
/// existing, visible ledger record ID holding that number (`12-strategist-and-owner-loop.md`
/// §4.3 & §8.2, M6-T04).
///
/// Refuses with `uncited_number` naming the exact 1-based line number on any uncited digit,
/// unknown record ID, restricted secret record (`n*`, `z*`, `db*`), embargoed/withdrawn record,
/// mismatched number, or fabricated origin tag.
pub fn validate_strategist_notebook(ledger: &Ledger, text: &str) -> Result<()> {
    validate_strategist_notebook_with_clearance(ledger, text, None)
}

/// Validates a strategist notebook with optional provider clearance enforcement.
pub fn validate_strategist_notebook_with_clearance(
    ledger: &Ledger,
    text: &str,
    clearance: Option<&VendorClearance>,
) -> Result<()> {
    let known_hashes = collect_known_hashes(ledger)?;

    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let citations = parse_notebook_citations(line);

        for cite in &citations {
            for rec_id in &cite.record_ids {
                verify_visible_notebook_record(ledger, rec_id, line_no, clearance)?;
                if let Some(ref claimed_origin) = cite.origin_tag {
                    verify_record_origin_tag(ledger, rec_id, claimed_origin, line_no)?;
                }
            }
        }

        let numbers = extract_numbers_in_line(line, &known_hashes);
        for num in numbers {
            let trailing = citations.iter().find(|c| c.start >= num.end);
            let leading_quote = citations
                .iter()
                .rev()
                .find(|c| c.end <= num.start && c.followed_by_colon);

            let cite = trailing.or(leading_quote).ok_or_else(|| {
                HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} contains uncited number '{}'",
                    num.raw
                ))
            })?;

            let mut matched = false;
            for rec_id in &cite.record_ids {
                if notebook_record_holds_number(ledger, rec_id, num.value)? {
                    matched = true;
                    break;
                }
            }
            if !matched {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} number '{}' is not held by cited record(s) {:?}",
                    num.raw, cite.record_ids
                )));
            }
        }
    }

    Ok(())
}

/// Validates and stores a strategist notebook (and optional digest with immutable hard header)
/// as content-addressed blobs, recording `strategist.noted` (`by: "runner"`).
///
/// Automatically resolves provider clearance from `strategist_run` (when `run_id` is recorded)
/// and validates both `notebook_text` and any `digest_body`.
pub fn record_strategist_notebook(
    ledger: &mut Ledger,
    goal_id: &str,
    run_id: &str,
    notebook_text: &str,
    digest_body: Option<&str>,
    compacted: bool,
) -> Result<(EventRecord, String, Option<String>)> {
    let clearance = ledger
        .connection()
        .query_row(
            "SELECT provider FROM strategist_run WHERE id = ?1",
            [run_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|prov| compute_vendor_clearance(ledger, &prov))
        .transpose()?;

    record_strategist_notebook_with_clearance(
        ledger,
        goal_id,
        run_id,
        notebook_text,
        digest_body,
        compacted,
        clearance.as_ref(),
    )
}

/// Validates (with explicit optional [`VendorClearance`]) and stores a strategist notebook
/// and optional digest body as content-addressed blobs, recording `strategist.noted`.
pub fn record_strategist_notebook_with_clearance(
    ledger: &mut Ledger,
    goal_id: &str,
    run_id: &str,
    notebook_text: &str,
    digest_body: Option<&str>,
    compacted: bool,
    clearance: Option<&VendorClearance>,
) -> Result<(EventRecord, String, Option<String>)> {
    validate_strategist_notebook_with_clearance(ledger, notebook_text, clearance)?;
    if let Some(body) = digest_body {
        let cleaned_body = strip_forged_header_blocks(body);
        validate_strategist_notebook_with_clearance(ledger, &cleaned_body, clearance)?;
    }

    let notebook_hash = ledger.store_blob(notebook_text.as_bytes())?;
    let digest_hash = match digest_body {
        Some(body) => {
            let full_digest = prepend_hard_ledger_header(ledger, goal_id, body)?;
            Some(ledger.store_blob(full_digest.as_bytes())?)
        }
        None => None,
    };

    let note_id = ledger.next_id("sn")?;
    let mut data = json!({
        "id": note_id,
        "goal": goal_id,
        "run": run_id,
        "notebook": notebook_hash,
        "valid": true,
        "compacted": compacted,
    });
    if let Some(ref dh) = digest_hash {
        data.as_object_mut()
            .unwrap()
            .insert("digest".to_string(), json!(dh));
    }
    let ev = ledger.append("strategist.noted", "runner", data)?;
    Ok((ev, notebook_hash, digest_hash))
}

#[derive(Debug)]
struct NotebookCitation {
    start: usize,
    end: usize,
    record_ids: Vec<String>,
    origin_tag: Option<String>,
    followed_by_colon: bool,
}

#[derive(Debug)]
struct ExtractedNumber {
    raw: String,
    value: f64,
    start: usize,
    end: usize,
}

fn parse_notebook_citations(line: &str) -> Vec<NotebookCitation> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(close_rel) = line[i + 1..].find(']') {
                let close = i + 1 + close_rel;
                let inside = &line[i + 1..close];
                let mut ids = Vec::new();
                let mut origin_tag = None;
                let mut valid = true;

                for part in inside.split(',') {
                    let tok = part.trim();
                    if tok.is_empty() {
                        valid = false;
                        break;
                    }
                    if is_record_id(tok) {
                        ids.push(tok.to_string());
                    } else if matches!(
                        tok,
                        "measured"
                            | "derived"
                            | "read"
                            | "guessed"
                            | "observed"
                            | "graded"
                            | "owner"
                    ) {
                        origin_tag = Some(tok.to_string());
                    } else if matches!(tok, "outcome" | "leading" | "local") {
                        // Allowed rung tag beside record ID and origin (`[v44, observed, leading]`).
                    } else {
                        valid = false;
                        break;
                    }
                }

                if valid && !ids.is_empty() {
                    let end = close + 1;
                    let followed_by_colon = line[end..].starts_with(':');
                    out.push(NotebookCitation {
                        start: i,
                        end,
                        record_ids: ids,
                        origin_tag,
                        followed_by_colon,
                    });
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }

    out
}

fn verify_visible_notebook_record(
    ledger: &Ledger,
    rec_id: &str,
    line_no: usize,
    clearance: Option<&VendorClearance>,
) -> Result<()> {
    let Some((prefix, _)) = split_id(rec_id) else {
        return Err(HxCoreError::Epistemic(format!(
            "uncited_number: line {line_no} cites malformed record id '{rec_id}'"
        )));
    };
    // Restricted stores can NEVER be cited by a strategist notebook.
    if matches!(prefix, "n" | "z" | "db") {
        return Err(HxCoreError::Epistemic(format!(
            "uncited_number: line {line_no} cites restricted record '{rec_id}' (D64)"
        )));
    }
    let conn = ledger.connection();

    // Strategist-specific visibility guards (exploit, pre-verdict `continue`, `break` leg,
    // non-work legs, embargoed legs/series/claims).
    match prefix {
        "c" => {
            #[allow(clippy::type_complexity)]
            let row: Option<(String, Option<String>, String, Option<String>, i64)> = conn
                .query_row(
                    "SELECT class, sealed_to, origin, embargo, withdrawn FROM claim WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((cls_s, sealed_to, origin, embargo, withdrawn)) = row else {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites unknown claim '{rec_id}'"
                )));
            };
            if withdrawn != 0 || embargo.is_some() {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites embargoed or withdrawn claim '{rec_id}'"
                )));
            }
            let rc = RecordClass::from_parts(Some(&cls_s), sealed_to.as_deref())?;
            if origin == "measured" && rc == RecordClass::Open {
                return Err(HxCoreError::Epistemic(format!(
                    "class: line {line_no} cites D35 open measured claim '{rec_id}'"
                )));
            }
        }
        "v" => {
            let row: Option<(String, String, Option<String>)> = conn
                .query_row(
                    "SELECT s.use, v.outcome, q.kind \
                     FROM verdict v \
                     JOIN series s ON v.series = s.id \
                     LEFT JOIN question q ON s.question = q.id \
                     WHERE v.id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((s_use, outcome, q_kind)) = row else {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites unknown verdict '{rec_id}'"
                )));
            };
            if s_use == "exploit" || q_kind.as_deref() == Some("break") {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites restricted exploit/break verdict '{rec_id}'"
                )));
            }
            if outcome == "continue" {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites pre-verdict continue look '{rec_id}' (D26)"
                )));
            }
        }
        "s" | "j" | "t" => {
            let series_row: Option<(String, String, Option<String>, Option<String>)> = match prefix
            {
                "s" => conn
                    .query_row(
                        "SELECT s.id, s.use, q.kind, q.state \
                         FROM series s LEFT JOIN question q ON s.question = q.id \
                         WHERE s.id = ?1",
                        [rec_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?,
                "j" => conn
                    .query_row(
                        "SELECT s.id, s.use, q.kind, q.state \
                         FROM job j JOIN series s ON j.series = s.id \
                         LEFT JOIN question q ON s.question = q.id \
                         WHERE j.id = ?1",
                        [rec_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?,
                "t" => conn
                    .query_row(
                        "SELECT s.id, s.use, q.kind, q.state \
                         FROM trial t JOIN job j ON t.job = j.id \
                         JOIN series s ON j.series = s.id \
                         LEFT JOIN question q ON s.question = q.id \
                         WHERE t.id = ?1",
                        [rec_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?,
                _ => unreachable!(),
            };
            let Some((series_id, s_use, q_kind, q_state)) = series_row else {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites unknown measurement '{rec_id}'"
                )));
            };
            if s_use == "exploit" || q_kind.as_deref() == Some("break") {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites restricted exploit/break measurement '{rec_id}'"
                )));
            }
            if q_state.as_deref() != Some("closed") {
                let has_decisive: i64 = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM verdict WHERE series = ?1 AND outcome <> 'continue')",
                    [&series_id],
                    |r| r.get(0),
                )?;
                if has_decisive == 0 {
                    return Err(HxCoreError::Epistemic(format!(
                        "uncited_number: line {line_no} cites pre-verdict measurement '{rec_id}' (D26)"
                    )));
                }
            }
        }
        "l" => {
            let row: Option<(Option<String>, String, Option<String>)> = conn
                .query_row(
                    "SELECT l.question, l.purpose, q.kind \
                     FROM leg l LEFT JOIN question q ON l.question = q.id \
                     WHERE l.id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((q_opt, purpose, q_kind)) = row else {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites unknown leg '{rec_id}'"
                )));
            };
            if purpose != "work" || q_kind.as_deref() == Some("break") {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites non-work or break leg '{rec_id}'"
                )));
            }
            if let Some(qid) = q_opt {
                if EmbargoedLegs::load(conn)?.covers(rec_id, Some(&qid)) {
                    return Err(HxCoreError::Epistemic(format!(
                        "uncited_number: line {line_no} cites embargoed leg '{rec_id}'"
                    )));
                }
            }
        }
        "pr" => {
            let goal_opt: Option<String> = conn
                .query_row("SELECT goal FROM proposal WHERE id = ?1", [rec_id], |r| {
                    r.get(0)
                })
                .optional()?;
            let Some(gid) = goal_opt else {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites unknown proposal '{rec_id}'"
                )));
            };
            if let Some(vc) = clearance {
                let rc = effective_class_of_record(ledger, &gid)?;
                if !vc.allows_record(&rc) {
                    return Err(HxCoreError::Epistemic(format!(
                        "class: line {line_no} cites proposal '{rec_id}' above provider clearance"
                    )));
                }
            }
            return Ok(());
        }
        "sr" => {
            let goal_opt: Option<String> = conn
                .query_row(
                    "SELECT goal FROM strategist_run WHERE id = ?1",
                    [rec_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(gid) = goal_opt else {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites unknown strategist run '{rec_id}'"
                )));
            };
            if let Some(vc) = clearance {
                let rc = effective_class_of_record(ledger, &gid)?;
                if !vc.allows_record(&rc) {
                    return Err(HxCoreError::Epistemic(format!(
                        "class: line {line_no} cites strategist run '{rec_id}' above provider clearance"
                    )));
                }
            }
            return Ok(());
        }
        "r" => {
            let exists: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM release WHERE id = ?1)",
                [rec_id],
                |r| r.get(0),
            )?;
            if exists == 0 {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites unknown release '{rec_id}'"
                )));
            }
            if let Some(vc) = clearance {
                if vc.clearance < PrivacyClass::Private {
                    return Err(HxCoreError::Epistemic(format!(
                        "class: line {line_no} cites release '{rec_id}' above provider clearance"
                    )));
                }
            }
            return Ok(());
        }
        "q" => {
            let kind_opt: Option<String> = conn
                .query_row("SELECT kind FROM question WHERE id = ?1", [rec_id], |r| {
                    r.get(0)
                })
                .optional()?;
            let Some(kind) = kind_opt else {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites unknown question '{rec_id}'"
                )));
            };
            if kind == "break" {
                return Err(HxCoreError::Epistemic(format!(
                    "uncited_number: line {line_no} cites restricted break question '{rec_id}'"
                )));
            }
        }
        "p" | "b" | "x" | "u" | "g" | "m" | "k" | "a" | "o" => {
            // Existence & class checked below via `effective_class_of_record` / `DispatchGate::check_record`.
        }
        _ => {
            return Err(HxCoreError::Epistemic(format!(
                "uncited_number: line {line_no} cites unknown record '{rec_id}'"
            )));
        }
    }

    // Route all standard ledger record prefixes through `DispatchGate::check_record`
    // (when provider clearance is known) or `effective_class_of_record` (for existence/D35).
    if let Some(vc) = clearance {
        let gate = DispatchGate::from_vendor_clearance(vc, None, None);
        gate.check_record(ledger, rec_id).map_err(|e| {
            HxCoreError::Epistemic(format!(
                "class: line {line_no} cites record '{rec_id}' denied by dispatch gate: {e}"
            ))
        })?;
    } else {
        effective_class_of_record(ledger, rec_id).map_err(|_| {
            HxCoreError::Epistemic(format!(
                "uncited_number: line {line_no} cites unknown record '{rec_id}'"
            ))
        })?;
    }
    Ok(())
}

fn verify_record_origin_tag(
    ledger: &Ledger,
    rec_id: &str,
    claimed_origin: &str,
    line_no: usize,
) -> Result<()> {
    let Some((prefix, _)) = split_id(rec_id) else {
        return Ok(());
    };
    let actual: Option<String> = match prefix {
        "c" => ledger
            .connection()
            .query_row("SELECT origin FROM claim WHERE id = ?1", [rec_id], |r| {
                r.get(0)
            })
            .optional()?,
        "v" => ledger
            .connection()
            .query_row("SELECT origin FROM verdict WHERE id = ?1", [rec_id], |r| {
                r.get(0)
            })
            .optional()?,
        "o" => Some("observed".to_string()),
        _ => None,
    };
    if let Some(actual_origin) = actual {
        if actual_origin != claimed_origin {
            return Err(HxCoreError::Epistemic(format!(
                "origin: line {line_no} cites '{rec_id}' with fabricated origin '{claimed_origin}', actual origin is '{actual_origin}' (D8/D64)"
            )));
        }
    }
    Ok(())
}

fn notebook_record_holds_number(ledger: &Ledger, rec_id: &str, number: f64) -> Result<bool> {
    let Some((prefix, _)) = split_id(rec_id) else {
        return Ok(false);
    };
    let conn = ledger.connection();
    match prefix {
        "q" => {
            let row: Option<(i64, Option<f64>, i64)> = conn
                .query_row(
                    "SELECT card_allowance, target, failures FROM question WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            Ok(row.is_some_and(|(a, t, f)| {
                approx_eq(a as f64, number)
                    || t.is_some_and(|v| approx_eq(v, number))
                    || approx_eq(f as f64, number)
            }))
        }
        "c" => {
            struct ClaimNum {
                value: Option<f64>,
                se: Option<f64>,
                jobs: Option<i64>,
                statement: String,
                scope: Option<String>,
                form: Option<String>,
                killed_by: Option<String>,
                count_behind: Option<String>,
            }
            let row: Option<ClaimNum> = conn
                .query_row(
                    "SELECT value, se, jobs, statement, scope, form, killed_by, count_behind \
                     FROM claim WHERE id = ?1 AND withdrawn = 0 AND embargo IS NULL",
                    [rec_id],
                    |r| {
                        Ok(ClaimNum {
                            value: r.get(0)?,
                            se: r.get(1)?,
                            jobs: r.get(2)?,
                            statement: r.get(3)?,
                            scope: r.get(4)?,
                            form: r.get(5)?,
                            killed_by: r.get(6)?,
                            count_behind: r.get(7)?,
                        })
                    },
                )
                .optional()?;
            let Some(cn) = row else {
                return Ok(false);
            };
            if cn.value.is_some_and(|v| approx_eq(v, number))
                || cn.se.is_some_and(|s| approx_eq(s, number))
                || cn.jobs.is_some_and(|j| approx_eq(j as f64, number))
            {
                return Ok(true);
            }
            for txt in [
                Some(cn.statement.as_str()),
                cn.scope.as_deref(),
                cn.form.as_deref(),
                cn.killed_by.as_deref(),
                cn.count_behind.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                if text_contains_number(txt, number) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "v" => {
            let row: Option<(f64, f64, i64, i64, String)> = conn
                .query_row(
                    "SELECT mean, se, jobs_used, protocol_version, plan FROM verdict WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((mean, se, jobs_used, proto, plan_json)) = row else {
                return Ok(false);
            };
            if approx_eq(mean, number)
                || approx_eq(se, number)
                || approx_eq(jobs_used as f64, number)
                || approx_eq(proto as f64, number)
            {
                return Ok(true);
            }
            if let Ok(plan_val) = serde_json::from_str::<Value>(&plan_json) {
                if json_contains_number(&plan_val, number) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "l" => {
            let row: Option<(Option<f64>, Option<String>)> = conn
                .query_row(
                    "SELECT agent_seconds, result_hash FROM leg WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((agent_seconds, result_hash)) = row else {
                return Ok(false);
            };
            if agent_seconds.is_some_and(|s| approx_eq(s, number)) {
                return Ok(true);
            }
            if let Some(hash) = result_hash {
                if let Ok(bytes) = ledger.read_blob(&hash) {
                    if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                        if json_contains_number(&val, number) {
                            return Ok(true);
                        }
                    }
                }
            }
            Ok(false)
        }
        "p" => {
            let row: Option<(Option<f64>, Option<f64>)> = conn
                .query_row("SELECT value, se FROM piece WHERE id = ?1", [rec_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            Ok(row.is_some_and(|(v, s)| {
                v.is_some_and(|x| approx_eq(x, number)) || s.is_some_and(|x| approx_eq(x, number))
            }))
        }
        "x" => {
            #[allow(clippy::type_complexity)]
            let row: Option<(
                f64,
                f64,
                f64,
                f64,
                Option<f64>,
                Option<f64>,
                Option<f64>,
                Option<i64>,
            )> = conn
                .query_row(
                    "SELECT local_mean, official_mean, offset_value, error, \
                            slope, intercept, residual, points \
                     FROM calibration WHERE id = ?1",
                    [rec_id],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    },
                )
                .optional()?;
            Ok(row.is_some_and(|(lm, om, off, err, sl, ic, res, pts)| {
                approx_eq(lm, number)
                    || approx_eq(om, number)
                    || approx_eq(off, number)
                    || approx_eq(err, number)
                    || sl.is_some_and(|v| approx_eq(v, number))
                    || ic.is_some_and(|v| approx_eq(v, number))
                    || res.is_some_and(|v| approx_eq(v, number))
                    || pts.is_some_and(|v| approx_eq(v as f64, number))
            }))
        }
        "o" => {
            let row: Option<(f64, Option<i64>)> = conn
                .query_row(
                    "SELECT value, horizon_s FROM observation WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(row.is_some_and(|(v, h)| {
                approx_eq(v, number) || h.is_some_and(|hs| approx_eq(hs as f64, number))
            }))
        }
        "g" => {
            let row: Option<(String, Option<String>, Option<String>)> = conn
                .query_row(
                    "SELECT charter, horizon, done_rule FROM goal WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((charter_blob, horizon, done_rule)) = row else {
                return Ok(false);
            };
            if horizon.is_some_and(|h| text_contains_number(&h, number)) {
                return Ok(true);
            }
            if let Some(dr) = done_rule {
                if let Ok(val) = serde_json::from_str::<Value>(&dr) {
                    if json_contains_number(&val, number) {
                        return Ok(true);
                    }
                }
            }
            if let Ok(bytes) = ledger.read_blob(&charter_blob) {
                let s = String::from_utf8_lossy(&bytes);
                if text_contains_number(&s, number) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "k" => {
            let row: Option<(i64, i64, Option<i64>)> = conn
                .query_row(
                    "SELECT version, audit_uses, audit_uses_max FROM judge WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            Ok(row.is_some_and(|(v, u, m)| {
                approx_eq(v as f64, number)
                    || approx_eq(u as f64, number)
                    || m.is_some_and(|mv| approx_eq(mv as f64, number))
            }))
        }
        "t" => {
            #[allow(clippy::type_complexity)]
            let row: Option<(Option<f64>, Option<f64>, Option<f64>, Option<String>)> = conn
                .query_row(
                    "SELECT score, seconds, start_temp_c, counters FROM trial WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((score, secs, temp, counters)) = row else {
                return Ok(false);
            };
            if score.is_some_and(|v| approx_eq(v, number))
                || secs.is_some_and(|v| approx_eq(v, number))
                || temp.is_some_and(|v| approx_eq(v, number))
            {
                return Ok(true);
            }
            if let Some(cj) = counters {
                if let Ok(val) = serde_json::from_str::<Value>(&cj) {
                    if json_contains_number(&val, number) {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
        "u" => {
            let row: Option<(String, String, Option<String>)> = conn
                .query_row(
                    "SELECT scores, pieces, note_hash FROM public_item WHERE id = ?1",
                    [rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((scores_json, pieces_json, note_hash)) = row else {
                return Ok(false);
            };
            if serde_json::from_str::<Value>(&scores_json)
                .is_ok_and(|v| json_contains_number(&v, number))
                || serde_json::from_str::<Value>(&pieces_json)
                    .is_ok_and(|v| json_contains_number(&v, number))
            {
                return Ok(true);
            }
            if let Some(h) = note_hash {
                if let Ok(bytes) = ledger.read_blob(&h) {
                    if text_contains_number(&String::from_utf8_lossy(&bytes), number) {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

// ---------------------------------------------------------------------------
// Proposals, capped `file` mode & unsteered lane protection (M6-06, M6-07)
// ---------------------------------------------------------------------------

/// Control action a strategist may request (`12-strategist-and-owner-loop.md` §5.1, D61, D67).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProposalAction {
    Ask,
    Pin,
    Drop,
    Reopen,
    /// Task-type routing proposal (`docs/spec/13-account-pools-and-routing.md` §3, D67).
    /// Always staged for explicit owner confirmation (`hx proposal accept`), never silently applied.
    Route,
}

/// Alias for [`ProposalAction`] used by M7 routing proposal callers (D67).
pub type ProposalKind = ProposalAction;

impl ProposalAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Pin => "pin",
            Self::Drop => "drop",
            Self::Reopen => "reopen",
            Self::Route => "route",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "ask" => Ok(Self::Ask),
            "pin" => Ok(Self::Pin),
            "drop" => Ok(Self::Drop),
            "reopen" => Ok(Self::Reopen),
            "route" => Ok(Self::Route),
            other => Err(HxCoreError::Epistemic(format!(
                "invalid proposal action '{other}': expected 'ask', 'pin', 'drop', 'reopen', or 'route'"
            ))),
        }
    }
}

/// Structured routing payload carried inside a [`ProposalRequest`] with `action == ProposalAction::Route` (D67).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteProposalSpec {
    pub question_kind: String,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub preferred_slot: Option<String>,
    #[serde(default)]
    pub preferred_family: Option<String>,
    #[serde(default)]
    pub preferred_model: Option<String>,
    #[serde(default)]
    pub fallback: RouteFallback,
    #[serde(default)]
    pub rule_id: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// Request emitted by the strategist to propose or file a strategic control action (D61, D62).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposalRequest {
    pub goal_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    pub action: ProposalAction,
    /// Target question ID for `pin`, `drop`, `reopen`.
    #[serde(default)]
    pub target_question: Option<String>,
    /// Question fields for `ask`.
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub statement: Option<String>,
    #[serde(default)]
    pub pool: Option<String>,
    #[serde(default)]
    pub price: Option<String>,
    #[serde(default)]
    pub target: Option<f64>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub closure: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub card_allowance: Option<i64>,
    /// Forbidden method/instructions prose fields: any non-empty value is refused (D61).
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    /// Explicitly targeting the unsteered lane is refused immediately (`unsteered_lane`, D62).
    #[serde(default)]
    pub target_unsteered: bool,
    /// Optional RFC-3339 timestamp for deterministic 24-hour cap testing on virtual clocks.
    #[serde(default)]
    pub now_ts: Option<String>,
}

impl ProposalRequest {
    /// Constructs a method-free `ask` proposal request.
    pub fn ask(
        goal_id: impl Into<String>,
        kind: impl Into<String>,
        statement: impl Into<String>,
    ) -> Self {
        Self {
            goal_id: goal_id.into(),
            run_id: None,
            action: ProposalAction::Ask,
            target_question: None,
            kind: Some(kind.into()),
            statement: Some(statement.into()),
            pool: None,
            price: None,
            target: None,
            sources: Vec::new(),
            closure: None,
            base: None,
            card_allowance: None,
            method: None,
            instructions: None,
            target_unsteered: false,
            now_ts: None,
        }
    }

    /// Constructs a `pin`, `drop`, or `reopen` proposal request targeting an existing question.
    pub fn target_action(
        goal_id: impl Into<String>,
        action: ProposalAction,
        target_question: impl Into<String>,
    ) -> Self {
        Self {
            goal_id: goal_id.into(),
            run_id: None,
            action,
            target_question: Some(target_question.into()),
            kind: None,
            statement: None,
            pool: None,
            price: None,
            target: None,
            sources: Vec::new(),
            closure: None,
            base: None,
            card_allowance: None,
            method: None,
            instructions: None,
            target_unsteered: false,
            now_ts: None,
        }
    }

    /// Constructs a `route` proposal request (`ProposalAction::Route`, D67).
    ///
    /// Always staged for explicit owner confirmation (`hx proposal accept`), never silently
    /// applied in `file` mode, and never constrains the D62 unsteered exploratory lane.
    pub fn route(
        goal_id: impl Into<String>,
        question_kind: impl Into<String>,
        preferred_slot: Option<String>,
        preferred_family: Option<String>,
        preferred_model: Option<String>,
        fallback: RouteFallback,
        tag: Option<String>,
    ) -> Self {
        let question_kind = question_kind.into();
        let spec = RouteProposalSpec {
            question_kind: question_kind.clone(),
            tag: tag.clone(),
            preferred_slot,
            preferred_family,
            preferred_model,
            fallback,
            rule_id: None,
            note: None,
        };
        let encoded = serde_json::to_string(&spec).expect("RouteProposalSpec serialization");
        Self {
            goal_id: goal_id.into(),
            run_id: None,
            action: ProposalAction::Route,
            target_question: None,
            kind: Some(question_kind),
            statement: Some(encoded),
            pool: tag,
            price: None,
            target: None,
            sources: Vec::new(),
            closure: None,
            base: None,
            card_allowance: None,
            method: None,
            instructions: None,
            target_unsteered: false,
            now_ts: None,
        }
    }

    /// Attaches an optional human rationale note to a `route` proposal request.
    pub fn with_route_note(mut self, note: impl Into<String>) -> Self {
        if let Ok(mut spec) = self.parse_route_spec() {
            spec.note = Some(note.into());
            self.statement =
                Some(serde_json::to_string(&spec).expect("RouteProposalSpec serialization"));
        }
        self
    }

    /// Attaches an explicit `rule_id` to a `route` proposal request.
    pub fn with_route_rule_id(mut self, rule_id: impl Into<String>) -> Self {
        if let Ok(mut spec) = self.parse_route_spec() {
            spec.rule_id = Some(rule_id.into());
            self.statement =
                Some(serde_json::to_string(&spec).expect("RouteProposalSpec serialization"));
        }
        self
    }

    /// Extracts and parses the [`RouteProposalSpec`] carried by a `route` proposal request.
    pub fn parse_route_spec(&self) -> Result<RouteProposalSpec> {
        if self.action != ProposalAction::Route {
            return Err(HxCoreError::Epistemic(format!(
                "parse_route_spec called on non-route proposal action '{}'",
                self.action.as_str()
            )));
        }
        let raw = self
            .statement
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                HxCoreError::Epistemic(
                    "route proposal requires encoded RouteProposalSpec payload".to_string(),
                )
            })?;
        let mut spec: RouteProposalSpec = serde_json::from_str(raw).map_err(|e| {
            HxCoreError::Epistemic(format!("invalid route proposal specification JSON: {e}"))
        })?;
        if spec.question_kind.trim().is_empty() {
            if let Some(ref k) = self.kind {
                spec.question_kind = k.trim().to_string();
            }
        }
        if spec.tag.is_none() {
            spec.tag = self.pool.clone();
        }
        Ok(spec)
    }
}

/// Outcome of [`stage_or_file_proposal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProposalOutcome {
    /// Staged in `proposal` table (`state = "staged"`) waiting for owner acceptance.
    Staged { proposal_id: String, event_seq: u64 },
    /// Filed directly in `file` mode as `question` (`origin = "strategist"`).
    Filed { question_id: String, event_seq: u64 },
}

/// Result of [`accept_proposal`] by the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedProposal {
    pub proposal_id: String,
    pub action: ProposalAction,
    /// Created/modified question ID, or persisted `rule_id` for `ProposalAction::Route`.
    pub question_id: String,
    /// Populated with the persisted `rule_id` when `action == ProposalAction::Route` (D67).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    pub event_seq: u64,
}

/// Stored row from the `proposal` table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposalRecord {
    pub id: String,
    pub goal: String,
    pub run: Option<String>,
    pub action: String,
    pub state: String,
    pub payload: Value,
    pub question: Option<String>,
    pub reason: Option<String>,
    pub created_at: String,
    pub changed_at: String,
}

/// Validates and either stages a proposal (`propose` mode, or `pin`/`drop`/`reopen` in any mode)
/// or files a strategist question directly (`file` mode for `ask`, up to daily & open-queue caps).
///
/// Order of checks (D61, D62, M6-06, M6-07):
/// 1. **Unsteered lane protection FIRST (`unsteered_lane`):** refuses any request targeting an
///    unsteered question or reserving/colliding with an active unsteered lane pool.
/// 2. **Method-free check (`method_prose_forbidden`):** refuses any non-empty `method` or
///    `instructions` prose field (D61).
/// 3. **Standard admission checks:** duplicate check, unaddressed closure check on current base,
///    `stale_price` check, source visibility & class inheritance (never downgrades class), and
///    provider clearance check.
/// 4. **Mode dispatch:**
///    - `propose` mode (default), or `pin`/`drop`/`reopen` in either mode -> stages `proposal.changed`
///      (`state: "staged"`, `by: "runner"`).
///    - `file` mode (`ask` only) -> enforces `< 6` open/active queue cap and `< 4` per 24h daily cap
///      (`strategist_cap`), then appends `question.created` (`origin: "strategist"`, `unsteered: false`).
pub fn stage_or_file_proposal(
    ledger: &mut Ledger,
    req: &ProposalRequest,
) -> Result<ProposalOutcome> {
    let (goal_state, charter, _, _) = load_charter(ledger, &req.goal_id)?;
    if matches!(
        goal_state,
        CharterState::Done | CharterState::Ended | CharterState::Stopped
    ) {
        return Err(HxCoreError::Epistemic(format!(
            "goal_closed: goal '{}' is in terminal state '{}'",
            req.goal_id,
            goal_state.as_str()
        )));
    }

    // 1. Unsteered lane protection FIRST (D62, M6-07, M6-T06).
    check_unsteered_lane_protection(ledger, req)?;

    // 2. Method-free enforcement (D61, M6-T05).
    if req.method.as_deref().is_some_and(|s| !s.trim().is_empty())
        || req
            .instructions
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    {
        return Err(HxCoreError::Epistemic(
            "method_prose_forbidden: strategist proposals must supply targets only, never method or instructions prose (D61)"
                .to_string(),
        ));
    }

    // 3. Action-specific validation & standard admission checks.
    let mode = effective_strategist_mode(ledger, &req.goal_id, &charter)?;
    let (payload, resolved_class, resolved_base) = match req.action {
        ProposalAction::Ask => {
            let (cls, base_id) = validate_ask_admission(ledger, &charter, req)?;
            let kind = req.kind.as_deref().unwrap().trim();
            let statement = req.statement.as_deref().unwrap().trim();
            let card_allowance = req
                .card_allowance
                .unwrap_or(DEFAULT_STRATEGIST_CARD_ALLOWANCE);
            let mut p = json!({
                "kind": kind,
                "statement": statement,
                "pool": req.pool,
                "price": req.price,
                "target": req.target,
                "sources": req.sources,
                "closure": req.closure,
                "base": base_id,
                "class": cls.level().as_str(),
                "card_allowance": card_allowance,
            });
            if let Some(st) = cls.sealed_to() {
                p.as_object_mut()
                    .unwrap()
                    .insert("sealed_to".to_string(), json!(st));
            }
            (p, Some(cls), base_id)
        }
        ProposalAction::Pin | ProposalAction::Drop | ProposalAction::Reopen => {
            let target_q = req
                .target_question
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    HxCoreError::Epistemic(format!(
                        "proposal action '{}' requires target_question",
                        req.action.as_str()
                    ))
                })?;
            let exists: i64 = ledger.connection().query_row(
                "SELECT EXISTS(SELECT 1 FROM question WHERE id = ?1)",
                [target_q],
                |r| r.get(0),
            )?;
            if exists == 0 {
                return Err(HxCoreError::NotFound(format!("question '{target_q}'")));
            }
            let mut p = json!({
                "target_question": target_q,
                "sources": req.sources,
            });
            if let Some(ref cid) = req.closure {
                p.as_object_mut()
                    .unwrap()
                    .insert("closure".to_string(), json!(cid));
            }
            if let Some(ref stmt) = req.statement {
                p.as_object_mut()
                    .unwrap()
                    .insert("statement".to_string(), json!(stmt));
            }
            (p, None, None)
        }
        ProposalAction::Route => {
            let spec = req.parse_route_spec()?;
            for src in &req.sources {
                let s = src.trim();
                if !s.is_empty() {
                    verify_visible_notebook_record(ledger, s, 1, None)?;
                }
            }
            let preview_rule = RoutingRule {
                rule_id: spec
                    .rule_id
                    .clone()
                    .unwrap_or_else(|| "rr_preview".to_string()),
                goal: Some(req.goal_id.clone()),
                question_kind: spec.question_kind.clone(),
                tag: spec.tag.clone(),
                preferred_slot: spec.preferred_slot.clone(),
                preferred_family: spec.preferred_family.clone(),
                preferred_model: spec.preferred_model.clone(),
                fallback: spec.fallback,
                enabled: true,
                note: spec.note.clone(),
            };
            validate_routing_rule(&preview_rule)?;
            let p = json!({
                "goal": req.goal_id,
                "question_kind": spec.question_kind,
                "tag": spec.tag,
                "preferred_slot": spec.preferred_slot,
                "preferred_family": spec.preferred_family,
                "preferred_model": spec.preferred_model,
                "fallback": spec.fallback.as_str(),
                "rule_id": spec.rule_id,
                "note": spec.note,
                "sources": req.sources,
            });
            (p, None, None)
        }
    };

    // 4. Mode dispatch: `file` mode files `ask` directly up to caps; `pin`/`drop`/`reopen` ALWAYS stage.
    if mode == StrategistMode::File && req.action == ProposalAction::Ask {
        enforce_file_mode_caps(ledger, &req.goal_id, req.now_ts.as_deref())?;
        let cls = resolved_class.expect("validated above");
        let q_id = ledger.next_id("q")?;
        let kind = req.kind.as_deref().unwrap().trim();
        let statement = req.statement.as_deref().unwrap().trim();
        let card_allowance = req
            .card_allowance
            .unwrap_or(DEFAULT_STRATEGIST_CARD_ALLOWANCE);

        let mut q_data = json!({
            "id": q_id,
            "kind": kind,
            "statement": statement,
            "class": cls.level().as_str(),
            "origin": "strategist",
            "unsteered": false,
            "card_allowance": card_allowance,
            "goal": req.goal_id,
            "sources": req.sources,
        });
        let obj = q_data.as_object_mut().unwrap();
        if let Some(st) = cls.sealed_to() {
            obj.insert("sealed_to".to_string(), json!(st));
        }
        if let Some(ref pool) = req.pool {
            obj.insert("pool".to_string(), json!(pool));
        }
        if let Some(ref price) = req.price {
            obj.insert("price".to_string(), json!(price));
        }
        if let Some(target) = req.target {
            obj.insert("target".to_string(), json!(target));
        }
        if let Some(ref base_id) = resolved_base {
            obj.insert("base".to_string(), json!(base_id));
        }
        let ev = ledger.append("question.created", "runner", q_data)?;
        return Ok(ProposalOutcome::Filed {
            question_id: q_id,
            event_seq: ev.seq,
        });
    }

    // Stage as proposal (`state = "staged"`).
    let pr_id = ledger.next_id("pr")?;
    let mut pr_data = json!({
        "id": pr_id,
        "goal": req.goal_id,
        "action": req.action.as_str(),
        "state": "staged",
        "payload": payload,
    });
    if let Some(ref run_id) = req.run_id {
        pr_data
            .as_object_mut()
            .unwrap()
            .insert("run".to_string(), json!(run_id));
    }
    if let Some(ref tq) = req.target_question {
        pr_data
            .as_object_mut()
            .unwrap()
            .insert("question".to_string(), json!(tq));
    }
    let ev = ledger.append("proposal.changed", "runner", pr_data)?;
    Ok(ProposalOutcome::Staged {
        proposal_id: pr_id,
        event_seq: ev.seq,
    })
}

/// Owner accepts a staged proposal (`hx proposal accept <id>`, D61, M6-06, M6-T05).
///
/// Only `by == "owner"` may accept. Executes the staged action (`ask` -> `question.created`
/// with `origin: "owner"` and proposal ID recorded; `pin`/`drop`/`reopen` -> `question.changed`)
/// and transitions the proposal to `state: "accepted"`.
pub fn accept_proposal(
    ledger: &mut Ledger,
    proposal_id: &str,
    by: &str,
) -> Result<AcceptedProposal> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may accept a proposal, got by='{by}' (D61)"
        )));
    }
    let prop = load_proposal(ledger, proposal_id)?;
    if prop.state != "staged" {
        return Err(HxCoreError::Epistemic(format!(
            "proposal '{proposal_id}' is in state '{}', only 'staged' proposals may be accepted",
            prop.state
        )));
    }
    let action = ProposalAction::parse(&prop.action)?;
    let (goal_state, charter, _, _) = load_charter(ledger, &prop.goal)?;
    if matches!(
        goal_state,
        CharterState::Done | CharterState::Ended | CharterState::Stopped
    ) {
        return Err(HxCoreError::Epistemic(format!(
            "cannot accept proposal '{proposal_id}': goal '{}' is in terminal state '{}'",
            prop.goal,
            goal_state.as_str()
        )));
    }

    let (question_id, accepted_rule_id) = match action {
        ProposalAction::Ask => {
            let kind = prop
                .payload
                .get("kind")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    HxCoreError::Epistemic(format!(
                        "proposal '{proposal_id}' missing 'kind' in payload"
                    ))
                })?
                .to_string();
            let statement = prop
                .payload
                .get("statement")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    HxCoreError::Epistemic(format!(
                        "proposal '{proposal_id}' missing 'statement' in payload"
                    ))
                })?
                .to_string();
            let pool = prop
                .payload
                .get("pool")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let price = prop
                .payload
                .get("price")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let target = prop.payload.get("target").and_then(Value::as_f64);
            let sources: Vec<String> = prop
                .payload
                .get("sources")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let closure = prop
                .payload
                .get("closure")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let base = prop
                .payload
                .get("base")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let card_allowance = prop
                .payload
                .get("card_allowance")
                .and_then(Value::as_i64)
                .unwrap_or(DEFAULT_STRATEGIST_CARD_ALLOWANCE);

            // Re-run admission & unsteered checks at acceptance time so stale proposals cannot slip in.
            let check_req = ProposalRequest {
                goal_id: prop.goal.clone(),
                run_id: prop.run.clone(),
                action: ProposalAction::Ask,
                target_question: None,
                kind: Some(kind.clone()),
                statement: Some(statement.clone()),
                pool: pool.clone(),
                price: price.clone(),
                target,
                sources: sources.clone(),
                closure: closure.clone(),
                base: base.clone(),
                card_allowance: Some(card_allowance),
                method: None,
                instructions: None,
                target_unsteered: false,
                now_ts: None,
            };
            check_unsteered_lane_protection(ledger, &check_req)?;
            let (cls, resolved_base) = validate_ask_admission(ledger, &charter, &check_req)?;

            let q_id = ledger.next_id("q")?;
            let mut q_data = json!({
                "id": q_id,
                "kind": kind,
                "statement": statement,
                "class": cls.level().as_str(),
                "origin": "owner",
                "unsteered": false,
                "card_allowance": card_allowance,
                "goal": prop.goal,
                "sources": sources,
                "proposal": proposal_id,
            });
            let obj = q_data.as_object_mut().unwrap();
            if let Some(st) = cls.sealed_to() {
                obj.insert("sealed_to".to_string(), json!(st));
            }
            if let Some(ref p) = pool {
                obj.insert("pool".to_string(), json!(p));
            }
            if let Some(ref pr) = price {
                obj.insert("price".to_string(), json!(pr));
            }
            if let Some(t) = target {
                obj.insert("target".to_string(), json!(t));
            }
            if let Some(ref b) = resolved_base {
                obj.insert("base".to_string(), json!(b));
            }
            ledger.append("question.created", by, q_data)?;
            (q_id, None)
        }
        ProposalAction::Pin => {
            let tq = prop
                .question
                .clone()
                .or_else(|| {
                    prop.payload
                        .get("target_question")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                })
                .ok_or_else(|| {
                    HxCoreError::Epistemic(format!(
                        "proposal '{proposal_id}' missing target question"
                    ))
                })?;
            verify_target_question_belongs_to_goal(ledger, &tq, &prop.goal, proposal_id)?;
            if is_question_unsteered(ledger, &tq)? {
                return Err(HxCoreError::Epistemic(format!(
                    "unsteered_lane: cannot pin unsteered lane question '{tq}' via strategist proposal (D62)"
                )));
            }
            ledger.append("question.changed", by, json!({"id": tq, "pinned": true}))?;
            (tq, None)
        }
        ProposalAction::Drop => {
            let tq = prop
                .question
                .clone()
                .or_else(|| {
                    prop.payload
                        .get("target_question")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                })
                .ok_or_else(|| {
                    HxCoreError::Epistemic(format!(
                        "proposal '{proposal_id}' missing target question"
                    ))
                })?;
            verify_target_question_belongs_to_goal(ledger, &tq, &prop.goal, proposal_id)?;
            if is_question_unsteered(ledger, &tq)? {
                return Err(HxCoreError::Epistemic(format!(
                    "unsteered_lane: cannot drop unsteered lane question '{tq}' via strategist proposal (D62)"
                )));
            }
            ledger.append(
                "question.changed",
                by,
                json!({"id": tq, "state": "closed", "reason": "owner"}),
            )?;
            (tq, None)
        }
        ProposalAction::Reopen => {
            let tq = prop
                .question
                .clone()
                .or_else(|| {
                    prop.payload
                        .get("target_question")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                })
                .ok_or_else(|| {
                    HxCoreError::Epistemic(format!(
                        "proposal '{proposal_id}' missing target question"
                    ))
                })?;
            verify_target_question_belongs_to_goal(ledger, &tq, &prop.goal, proposal_id)?;
            if is_question_unsteered(ledger, &tq)? {
                return Err(HxCoreError::Epistemic(format!(
                    "unsteered_lane: cannot reopen unsteered lane question '{tq}' via strategist proposal (D62)"
                )));
            }
            ledger.append(
                "question.changed",
                by,
                json!({"id": tq, "state": "open", "reason": format!("reopened via proposal {proposal_id}")}),
            )?;
            (tq, None)
        }
        ProposalAction::Route => {
            let question_kind = prop
                .payload
                .get("question_kind")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    HxCoreError::Epistemic(format!(
                        "route proposal '{proposal_id}' missing 'question_kind' in payload"
                    ))
                })?
                .to_string();
            let fallback_str = prop
                .payload
                .get("fallback")
                .and_then(Value::as_str)
                .unwrap_or("auto");
            let fallback = RouteFallback::parse(fallback_str)?;
            let rule_id = match prop
                .payload
                .get("rule_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(explicit) => explicit.to_string(),
                None => ledger.next_id("rr")?,
            };
            let rule = RoutingRule {
                rule_id: rule_id.clone(),
                goal: Some(prop.goal.clone()),
                question_kind,
                tag: prop
                    .payload
                    .get("tag")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                preferred_slot: prop
                    .payload
                    .get("preferred_slot")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                preferred_family: prop
                    .payload
                    .get("preferred_family")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                preferred_model: prop
                    .payload
                    .get("preferred_model")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                fallback,
                enabled: true,
                note: prop
                    .payload
                    .get("note")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .or_else(|| Some(format!("accepted from proposal {proposal_id}"))),
            };
            upsert_routing_rule(ledger, &rule, by)?;
            (rule_id.clone(), Some(rule_id))
        }
    };

    let mut prop_event = json!({
        "id": proposal_id,
        "goal": prop.goal,
        "action": prop.action,
        "state": "accepted",
        "payload": prop.payload,
        "question": question_id,
        "by_owner": true,
    });
    if let Some(ref rid) = accepted_rule_id {
        prop_event
            .as_object_mut()
            .unwrap()
            .insert("rule_id".to_string(), json!(rid));
    }
    let ev = ledger.append("proposal.changed", by, prop_event)?;

    Ok(AcceptedProposal {
        proposal_id: proposal_id.to_string(),
        action,
        question_id,
        rule_id: accepted_rule_id,
        event_seq: ev.seq,
    })
}

/// Owner rejects a staged proposal (`hx proposal reject <id>`, D61, M6-06).
pub fn reject_proposal(
    ledger: &mut Ledger,
    proposal_id: &str,
    reason: Option<&str>,
    by: &str,
) -> Result<EventRecord> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may reject a proposal, got by='{by}' (D61)"
        )));
    }
    let prop = load_proposal(ledger, proposal_id)?;
    if prop.state != "staged" {
        return Err(HxCoreError::Epistemic(format!(
            "proposal '{proposal_id}' is in state '{}', only 'staged' proposals may be rejected",
            prop.state
        )));
    }
    let mut data = json!({
        "id": proposal_id,
        "goal": prop.goal,
        "action": prop.action,
        "state": "rejected",
        "payload": prop.payload,
        "by_owner": true,
    });
    if let Some(r) = reason {
        data.as_object_mut()
            .unwrap()
            .insert("reason".to_string(), json!(r));
    }
    ledger.append("proposal.changed", by, data)
}

/// Lists proposals from the SQLite view, optionally filtered by `goal_id` and `state`.
pub fn list_proposals(
    ledger: &Ledger,
    goal_id: Option<&str>,
    state_filter: Option<&str>,
) -> Result<Vec<ProposalRecord>> {
    let mut stmt = ledger.connection().prepare(
        "SELECT id, goal, run, action, state, payload, question, reason, created_at, changed_at \
         FROM proposal ORDER BY created_at ASC, id ASC",
    )?;
    let mut out = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let goal: String = r.get(1)?;
        let state: String = r.get(4)?;
        if goal_id.is_some_and(|g| g != goal) {
            continue;
        }
        if state_filter.is_some_and(|s| s != state) {
            continue;
        }
        let payload_raw: String = r.get(5)?;
        let payload: Value = serde_json::from_str(&payload_raw).unwrap_or(Value::Null);
        out.push(ProposalRecord {
            id: r.get(0)?,
            goal,
            run: r.get(2)?,
            action: r.get(3)?,
            state,
            payload,
            question: r.get(6)?,
            reason: r.get(7)?,
            created_at: r.get(8)?,
            changed_at: r.get(9)?,
        });
    }
    Ok(out)
}

fn load_proposal(ledger: &Ledger, proposal_id: &str) -> Result<ProposalRecord> {
    #[allow(clippy::type_complexity)]
    let row: Option<(
        String,
        String,
        Option<String>,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        String,
    )> = ledger
        .connection()
        .query_row(
            "SELECT id, goal, run, action, state, payload, question, reason, created_at, changed_at \
             FROM proposal WHERE id = ?1",
            [proposal_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            },
        )
        .optional()?;
    let Some((id, goal, run, action, state, payload_raw, question, reason, created_at, changed_at)) =
        row
    else {
        return Err(HxCoreError::NotFound(format!("proposal '{proposal_id}'")));
    };
    let payload: Value = serde_json::from_str(&payload_raw).unwrap_or(Value::Null);
    Ok(ProposalRecord {
        id,
        goal,
        run,
        action,
        state,
        payload,
        question,
        reason,
        created_at,
        changed_at,
    })
}

fn check_unsteered_lane_protection(ledger: &Ledger, req: &ProposalRequest) -> Result<()> {
    if req.target_unsteered {
        return Err(HxCoreError::Epistemic(
            "unsteered_lane: strategist cannot target the reserved unsteered exploratory lane (D62)"
                .to_string(),
        ));
    }

    if let Some(ref tq) = req.target_question {
        let qid = tq.trim();
        if !qid.is_empty() {
            let flag: Option<i64> = ledger
                .connection()
                .query_row("SELECT unsteered FROM question WHERE id = ?1", [qid], |r| {
                    r.get(0)
                })
                .optional()?;
            if flag.is_some_and(|v| v != 0) {
                return Err(HxCoreError::Epistemic(format!(
                    "unsteered_lane: question '{qid}' belongs to the unsteered exploratory lane and cannot be {}ed by the strategist (D62)",
                    req.action.as_str()
                )));
            }
        }
    }

    // If `ask` names a pool currently owned by an active/open/waiting unsteered lane question
    // on this goal, refuse with `unsteered_lane`.
    if req.action == ProposalAction::Ask {
        if let Some(ref pool) = req.pool {
            let pool_norm = pool.trim().to_ascii_lowercase();
            if !pool_norm.is_empty() {
                let mut stmt = ledger.connection().prepare(
                    "SELECT id, pool, goal FROM question \
                     WHERE unsteered = 1 AND state IN ('open','active','waiting')",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    let qid: String = r.get(0)?;
                    let q_pool: Option<String> = r.get(1)?;
                    let q_goal: Option<String> = r.get(2)?;
                    if q_goal.as_deref().is_some_and(|g| g != req.goal_id) {
                        continue;
                    }
                    if q_pool
                        .as_deref()
                        .is_some_and(|p| p.trim().to_ascii_lowercase() == pool_norm)
                    {
                        return Err(HxCoreError::Epistemic(format!(
                            "unsteered_lane: pool '{pool}' is reserved by unsteered question '{qid}' (D62)"
                        )));
                    }
                }
            }
        }
    }

    Ok(())
}

fn validate_ask_admission(
    ledger: &Ledger,
    charter: &Charter,
    req: &ProposalRequest,
) -> Result<(RecordClass, Option<String>)> {
    let kind = req
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            HxCoreError::Epistemic("proposal action 'ask' requires non-empty 'kind'".to_string())
        })?;
    if !matches!(kind, "account" | "build" | "lift" | "combine") {
        return Err(HxCoreError::Epistemic(format!(
            "strategist 'ask' kind '{kind}' refused: expected 'account', 'build', 'lift', or 'combine' (D61)"
        )));
    }
    let statement = req
        .statement
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            HxCoreError::Epistemic(
                "proposal action 'ask' requires non-empty 'statement'".to_string(),
            )
        })?;

    let conn = ledger.connection();

    // 1. Validate cited sources & stale prices (D11, D61, D64).
    let mut all_source_ids: Vec<String> = Vec::new();
    for src in &req.sources {
        let s = src.trim();
        if s.is_empty() {
            continue;
        }
        verify_visible_notebook_record(ledger, s, 1, None)?;
        all_source_ids.push(s.to_string());
    }
    if let Some(ref price_id) = req.price {
        let pid = price_id.trim();
        if !pid.is_empty() {
            let row: Option<(String, i64, i64, Option<String>)> = conn
                .query_row(
                    "SELECT kind, stale, withdrawn, embargo FROM claim WHERE id = ?1",
                    [pid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((ckind, stale, withdrawn, embargo)) = row else {
                return Err(HxCoreError::NotFound(format!("price claim '{pid}'")));
            };
            if ckind != "price" {
                return Err(HxCoreError::Epistemic(format!(
                    "claim '{pid}' has kind '{ckind}', expected 'price'"
                )));
            }
            if withdrawn != 0 || embargo.is_some() {
                return Err(HxCoreError::Epistemic(format!(
                    "price claim '{pid}' is withdrawn or embargoed"
                )));
            }
            if stale != 0 {
                return Err(HxCoreError::Epistemic(format!(
                    "stale_price: price claim '{pid}' is stale and must be re-measured (D11)"
                )));
            }
            all_source_ids.push(pid.to_string());
        }
    }
    // Also reject any stale price referenced inside `sources` for a `build` question.
    if kind == "build" {
        for src in &req.sources {
            if src.starts_with('c') {
                let row: Option<(String, i64)> = conn
                    .query_row("SELECT kind, stale FROM claim WHERE id = ?1", [src], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })
                    .optional()?;
                if let Some((ckind, stale)) = row {
                    if ckind == "price" && stale != 0 {
                        return Err(HxCoreError::Epistemic(format!(
                            "stale_price: build cites stale price claim '{src}' (D11)"
                        )));
                    }
                }
            }
        }
    }
    if let Some(ref cid) = req.closure {
        let c = cid.trim();
        if !c.is_empty() {
            verify_visible_notebook_record(ledger, c, 1, None)?;
            all_source_ids.push(c.to_string());
        }
    }

    // 2. Duplicate check against open/active/waiting questions (`05-work-lifecycle.md` §2.3).
    let norm_stmt = normalize_text(statement);
    {
        let mut stmt = conn.prepare(
            "SELECT id, kind, statement, goal FROM question \
             WHERE state IN ('open','active','waiting')",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let qid: String = r.get(0)?;
            let qk: String = r.get(1)?;
            let qs: String = r.get(2)?;
            let qg: Option<String> = r.get(3)?;
            if qg.as_deref().is_some_and(|g| g != req.goal_id) {
                continue;
            }
            if qk == kind && normalize_text(&qs) == norm_stmt {
                return Err(HxCoreError::Epistemic(format!(
                    "duplicate: open question '{qid}' already covers this {kind} statement"
                )));
            }
        }
    }

    // 3. Unaddressed closure check on current base (D9, `05-work-lifecycle.md` §2.3).
    let resolved_base = match req.base.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(b) => Some(b.to_string()),
        None => ledger.latest_base()?.map(|(id, _, _, _)| id),
    };
    if req.closure.is_none() {
        if let Some(ref base_id) = resolved_base {
            let mut stmt = conn.prepare(
                "SELECT id, form, scope, pool FROM claim \
                 WHERE kind = 'closure' AND base = ?1 \
                   AND withdrawn = 0 AND embargo IS NULL AND reopened_by IS NULL",
            )?;
            let mut rows = stmt.query([base_id])?;
            while let Some(r) = rows.next()? {
                let cid: String = r.get(0)?;
                let form: Option<String> = r.get(1)?;
                let _scope: Option<String> = r.get(2)?;
                if let Some(ref f) = form {
                    let nf = normalize_text(f);
                    if !nf.is_empty() && (nf == norm_stmt || norm_stmt.contains(&nf)) {
                        return Err(HxCoreError::Epistemic(format!(
                            "closed: unaddressed closure '{cid}' on base '{base_id}' already covers form '{f}' (D9)"
                        )));
                    }
                }
            }
        }
    }

    // 4. Class inheritance (strictest of goal class, resolved_base, and all sources; never downgrades).
    let mut class_sources = all_source_ids;
    if let Some(ref base_id) = resolved_base {
        class_sources.push(base_id.clone());
    }
    let goal_rc = RecordClass::from_parts(Some(&charter.goal.class), None)?;
    let derived_class = compute_derived_class(ledger, &class_sources, Some(goal_rc))?;

    // Check configured strategist provider clearance if one is named in the charter.
    if let Some(ref prov) = charter.strategist.provider {
        let vc = compute_vendor_clearance(ledger, prov)?;
        if !vc.allows_record(&derived_class) {
            return Err(HxCoreError::Epistemic(format!(
                "class: strategist provider '{prov}' (clearance '{}') is not cleared for derived question class '{}' (D64)",
                vc.clearance.as_str(),
                derived_class.level().as_str()
            )));
        }
    }

    Ok((derived_class, resolved_base))
}

fn enforce_file_mode_caps(ledger: &Ledger, goal_id: &str, now_ts: Option<&str>) -> Result<()> {
    let conn = ledger.connection();

    // Open-queue cap: refuse when 6 or more open/active questions already exist on this goal.
    let open_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM question WHERE goal = ?1 AND state IN ('open','active')",
        [goal_id],
        |r| r.get(0),
    )?;
    if open_count as usize >= FILE_MODE_MAX_OPEN_QUEUE {
        return Err(HxCoreError::Epistemic(format!(
            "strategist_cap: open/active queue has {open_count} questions (limit is {FILE_MODE_MAX_OPEN_QUEUE}) (D61)"
        )));
    }

    // Rolling 24-hour cap: at most 4 strategist-filed questions per 24h per goal.
    let now = match now_ts {
        Some(s) => DateTime::parse_from_rfc3339(s)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|e| HxCoreError::Epistemic(format!("invalid now_ts '{s}': {e}")))?,
        None => Utc::now(),
    };
    let cutoff = now - Duration::hours(24);

    let mut stmt =
        conn.prepare("SELECT created_at FROM question WHERE goal = ?1 AND origin = 'strategist'")?;
    let mut daily_count = 0usize;
    let mut rows = stmt.query([goal_id])?;
    while let Some(r) = rows.next()? {
        let created_s: String = r.get(0)?;
        if let Ok(dt) = DateTime::parse_from_rfc3339(&created_s) {
            let dt_utc = dt.with_timezone(&Utc);
            if dt_utc >= cutoff && dt_utc <= now + Duration::seconds(60) {
                daily_count += 1;
            }
        }
    }

    if daily_count >= FILE_MODE_MAX_PER_24H {
        return Err(HxCoreError::Epistemic(format!(
            "strategist_cap: strategist already filed {daily_count} questions in the last 24 hours (cap is {FILE_MODE_MAX_PER_24H}) (D61)"
        )));
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Read-only team feed (`hx feed` data layer, D63, M6-02, M6-T08)
// ---------------------------------------------------------------------------

/// One chronological entry in the owner team feed (`hx feed`, `12-strategist-and-owner-loop.md` §7.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedItem {
    pub ts: String,
    pub kind: String,
    pub record_id: String,
    pub goal_id: Option<String>,
    pub summary: String,
    pub details: Value,
}

/// Read-only chronological team stream directly from the SQLite view (works with supervisor down).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamFeed {
    pub goal_id: Option<String>,
    pub since_ts: Option<String>,
    pub items: Vec<FeedItem>,
    pub withheld_embargoed: usize,
}

impl TeamFeed {
    /// Formats the feed as human-readable plain text for `hx feed`.
    pub fn format_plain_text(&self) -> String {
        if self.items.is_empty() {
            return "No feed items.".to_string();
        }
        let mut lines = Vec::with_capacity(self.items.len());
        for item in &self.items {
            lines.push(format!(
                "[{}] {:<16} {} — {}",
                item.ts, item.kind, item.record_id, item.summary
            ));
        }
        lines.join("\n")
    }
}

/// Builds the read-only chronological team feed directly from the ledger SQLite view
/// (`docs/spec/12-strategist-and-owner-loop.md` §7.1, M6-02, M6-T08).
///
/// Works with the supervisor down. Includes:
/// - unembargoed closed leg outcomes (`summary`, `cards`, `surprises`, `verdict`),
/// - decisive verdicts (`mean ± se`, `origin`, `rung`),
/// - unembargoed `card`, `closure`, and `issue` claims,
/// - base promotions (with `audit` and `owner_confirmed`),
/// - observations,
/// - waiting strategist proposals (`state = 'staged'`).
///
/// Strictly withholds any embargoed claim/card and any embargoed leg's card and numbers,
/// and never reads `debrief`, `rating`, `anchor_set`, `exploit`, or raw vendor streams.
fn verify_target_question_belongs_to_goal(
    ledger: &Ledger,
    question_id: &str,
    goal_id: &str,
    proposal_id: &str,
) -> Result<()> {
    let q_goal: Option<Option<String>> = ledger
        .connection()
        .query_row(
            "SELECT goal FROM question WHERE id = ?1",
            [question_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(opt_goal) = q_goal else {
        return Err(HxCoreError::NotFound(format!(
            "proposal '{proposal_id}' target question '{question_id}'"
        )));
    };
    if opt_goal.as_deref() != Some(goal_id) {
        return Err(HxCoreError::Epistemic(format!(
            "proposal '{proposal_id}' target question '{question_id}' belongs to goal '{:?}', not '{goal_id}'",
            opt_goal
        )));
    }
    Ok(())
}

fn timestamp_is_before(ts: &str, cutoff: DateTime<Utc>) -> bool {
    match DateTime::parse_from_rfc3339(ts) {
        Ok(dt) => dt.with_timezone(&Utc) < cutoff,
        Err(_) => ts < cutoff.to_rfc3339().as_str(),
    }
}

/// A row held in memory, so that the ledger is not kept locked while it is worked on.
struct Row(Vec<SqlValue>);

impl Row {
    fn get<T: FromSql>(&self, i: usize) -> rusqlite::Result<T> {
        T::column_result(ValueRef::from(&self.0[i])).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(i, self.0[i].data_type(), Box::new(e))
        })
    }
}

fn collect_rows(conn: &Connection, sql: &str) -> rusqlite::Result<Vec<Row>> {
    let mut stmt = conn.prepare(sql)?;
    let columns = stmt.column_count();
    let rows = stmt.query_map([], |r| (0..columns).map(|i| r.get(i)).collect())?;
    rows.map(|row| row.map(Row)).collect()
}

pub fn build_team_feed(
    ledger: &Ledger,
    goal_id: Option<&str>,
    since_ts: Option<&str>,
) -> Result<TeamFeed> {
    let since_dt = match since_ts.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Some(
            DateTime::parse_from_rfc3339(s)
                .map(|dt| dt.with_timezone(&Utc))
                .map_err(|e| HxCoreError::Epistemic(format!("invalid since_ts '{s}': {e}")))?,
        ),
        None => None,
    };

    let conn = ledger.connection();
    let mut items: Vec<FeedItem> = Vec::new();
    let mut withheld_embargoed = 0usize;
    let embargo = EmbargoedLegs::load(conn)?;

    // 1. Closed leg outcomes (strictly withholding embargoed legs!).
    {
        let rows = collect_rows(
            conn,
            "SELECT l.id, l.question, q.goal, q.unsteered, l.family, l.end_class, \
                    l.result_hash, l.ended_at, q.kind \
             FROM leg l \
             JOIN question q ON l.question = q.id \
             WHERE l.purpose = 'work' AND l.state = 'closed' AND l.ended_at IS NOT NULL \
             ORDER BY l.ended_at ASC, l.id ASC",
        )?;
        for r in rows {
            let leg_id: String = r.get(0)?;
            let q_id: String = r.get(1)?;
            let q_goal: Option<String> = r.get(2)?;
            let unsteered: bool = r.get::<i64>(3)? != 0;
            let family: String = r.get(4)?;
            let end_class: Option<String> = r.get(5)?;
            let result_hash: Option<String> = r.get(6)?;
            let ended_at: String = r.get(7)?;
            let q_kind: String = r.get(8)?;

            if q_kind == "break" {
                continue;
            }
            if let Some(gid) = goal_id {
                if q_goal.as_deref() != Some(gid) {
                    continue;
                }
            }
            if since_dt.is_some_and(|dt| timestamp_is_before(&ended_at, dt)) {
                continue;
            }
            if embargo.covers(&leg_id, Some(&q_id)) {
                withheld_embargoed += 1;
                continue;
            }

            let mut summary = format!("leg {leg_id} ({family}) closed on {q_id}");
            let mut answer = None;
            let mut cards: Vec<Value> = Vec::new();
            let mut surprises: Vec<String> = Vec::new();
            if let Some(ref rh) = result_hash {
                if let Ok(bytes) = ledger.read_blob(rh) {
                    if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                        if let Some(s) = val.get("summary").and_then(Value::as_str) {
                            if !s.trim().is_empty() {
                                summary = s.trim().to_string();
                            }
                        }
                        answer = val
                            .get("answer")
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        if let Some(arr) = val.get("cards").and_then(Value::as_array) {
                            cards = arr.clone();
                        }
                        if let Some(arr) = val.get("surprises").and_then(Value::as_array) {
                            surprises = arr
                                .iter()
                                .filter_map(Value::as_str)
                                .map(ToString::to_string)
                                .collect();
                        }
                    }
                }
            }

            items.push(FeedItem {
                ts: ended_at,
                kind: "leg_outcome".to_string(),
                record_id: leg_id,
                goal_id: q_goal,
                summary,
                details: json!({
                    "question": q_id,
                    "family": family,
                    "unsteered": unsteered,
                    "end_class": end_class,
                    "answer": answer,
                    "cards": cards,
                    "surprises": surprises,
                }),
            });
        }
    }

    // 2. Decisive verdicts (excluding `continue`, `exploit`, and `break` legs).
    {
        let rows = collect_rows(
            conn,
            "SELECT v.id, v.series, s.question, v.outcome, v.mean, v.se, \
                    v.jobs_used, v.origin, v.rung, v.at \
             FROM verdict v \
             JOIN series s ON v.series = s.id \
             LEFT JOIN question q ON s.question = q.id \
             WHERE s.use <> 'exploit' \
               AND v.outcome <> 'continue' \
               AND COALESCE(q.kind, '') <> 'break' \
             ORDER BY v.at ASC, v.id ASC",
        )?;
        for r in rows {
            let vid: String = r.get(0)?;
            let series_id: String = r.get(1)?;
            let q_id: Option<String> = r.get(2)?;
            let goal_of_v = goal_for_verdict(conn, &vid)?;
            let outcome: String = r.get(3)?;
            let mean: f64 = r.get(4)?;
            let se: f64 = r.get(5)?;
            let jobs_used: i64 = r.get(6)?;
            let origin: String = r.get(7)?;
            let rung: Option<String> = r.get(8)?;
            let at: String = r.get(9)?;

            if let Some(gid) = goal_id {
                if goal_of_v.as_deref() != Some(gid) {
                    continue;
                }
            }
            if since_dt.is_some_and(|dt| timestamp_is_before(&at, dt)) {
                continue;
            }
            let rung_str = rung.as_deref().unwrap_or("unspecified");
            items.push(FeedItem {
                ts: at,
                kind: "verdict".to_string(),
                record_id: vid,
                goal_id: goal_of_v,
                summary: format!(
                    "{outcome} mean={mean:.4} ± {se:.4} ({origin}, {rung_str}) on {series_id}"
                ),
                details: json!({
                    "series": series_id,
                    "question": q_id,
                    "outcome": outcome,
                    "mean": mean,
                    "se": se,
                    "jobs_used": jobs_used,
                    "origin": origin,
                    "rung": rung,
                }),
            });
        }
    }

    // 3. Unembargoed cards, closures, and judge issues (count & withhold embargoed claims!).
    {
        let rows = collect_rows(
            conn,
            "SELECT c.id, c.kind, c.statement, c.origin, c.embargo, c.base, c.form, \
                    c.killed_by, c.scope, c.mechanism, c.count_behind, c.cheapest_test, \
                    c.judge, c.stage, c.direction, c.added_at, q.goal \
             FROM claim c \
             LEFT JOIN leg l ON c.leg = l.id \
             LEFT JOIN question q ON l.question = q.id \
             WHERE c.withdrawn = 0 AND c.kind IN ('card','closure','issue') \
             ORDER BY c.added_at ASC, c.id ASC",
        )?;
        for r in rows {
            let cid: String = r.get(0)?;
            let ckind: String = r.get(1)?;
            let statement: String = r.get(2)?;
            let origin: String = r.get(3)?;
            let embargo: Option<String> = r.get(4)?;
            let base: Option<String> = r.get(5)?;
            let form: Option<String> = r.get(6)?;
            let killed_by: Option<String> = r.get(7)?;
            let scope: Option<String> = r.get(8)?;
            let mechanism: Option<String> = r.get(9)?;
            let count_behind: Option<String> = r.get(10)?;
            let cheapest_test: Option<String> = r.get(11)?;
            let judge: Option<String> = r.get(12)?;
            let stage: Option<String> = r.get(13)?;
            let direction: Option<String> = r.get(14)?;
            let added_at: String = r.get(15)?;
            let q_goal: Option<String> = r.get(16)?;

            if let Some(gid) = goal_id {
                if let Some(ref qg) = q_goal {
                    if qg != gid {
                        continue;
                    }
                }
            }
            if since_dt.is_some_and(|dt| timestamp_is_before(&added_at, dt)) {
                continue;
            }
            if embargo.is_some() {
                withheld_embargoed += 1;
                continue;
            }
            items.push(FeedItem {
                ts: added_at,
                kind: ckind,
                record_id: cid,
                goal_id: q_goal,
                summary: statement,
                details: json!({
                    "origin": origin,
                    "base": base,
                    "form": form,
                    "killed_by": killed_by,
                    "scope": scope,
                    "mechanism": mechanism,
                    "count_behind": count_behind,
                    "cheapest_test": cheapest_test,
                    "judge": judge,
                    "stage": stage,
                    "direction": direction,
                }),
            });
        }
    }

    // 4. Base promotions.
    {
        let rows = collect_rows(
            conn,
            "SELECT id, commit_hash, origin, lineage, verdict, owner_confirmed, audit, since \
             FROM base ORDER BY since ASC, id ASC",
        )?;
        for r in rows {
            let bid: String = r.get(0)?;
            let commit_hash: String = r.get(1)?;
            let origin: String = r.get(2)?;
            let lineage: String = r.get(3)?;
            let verdict: Option<String> = r.get(4)?;
            let owner_confirmed: bool = r.get::<i64>(5)? != 0;
            let audit: Option<String> = r.get(6)?;
            let since: String = r.get(7)?;

            if since_dt.is_some_and(|dt| timestamp_is_before(&since, dt)) {
                continue;
            }
            items.push(FeedItem {
                ts: since,
                kind: "base_promoted".to_string(),
                record_id: bid.clone(),
                goal_id: None,
                summary: format!(
                    "base {bid} ({origin}, lineage {lineage}, audit={})",
                    audit.as_deref().unwrap_or("none")
                ),
                details: json!({
                    "commit_hash": commit_hash,
                    "origin": origin,
                    "lineage": lineage,
                    "verdict": verdict,
                    "owner_confirmed": owner_confirmed,
                    "audit": audit,
                }),
            });
        }
    }

    // 5. Observations.
    {
        let rows = collect_rows(
            conn,
            "SELECT o.id, o.metric, o.value, o.source, o.action, o.horizon_s, \
                    o.unexplained, o.read_at, a.goal \
             FROM observation o \
             LEFT JOIN action a ON o.action = a.id \
             ORDER BY o.read_at ASC, o.id ASC",
        )?;
        for r in rows {
            let oid: String = r.get(0)?;
            let metric: String = r.get(1)?;
            let value: f64 = r.get(2)?;
            let source: String = r.get(3)?;
            let action: Option<String> = r.get(4)?;
            let horizon_s: Option<i64> = r.get(5)?;
            let unexplained: bool = r.get::<i64>(6)? != 0;
            let read_at: String = r.get(7)?;
            let a_goal: Option<String> = r.get(8)?;

            if let Some(gid) = goal_id {
                if let Some(ref ag) = a_goal {
                    if !ag.is_empty() && ag != gid {
                        continue;
                    }
                }
            }
            if since_dt.is_some_and(|dt| timestamp_is_before(&read_at, dt)) {
                continue;
            }
            items.push(FeedItem {
                ts: read_at,
                kind: "observation".to_string(),
                record_id: oid,
                goal_id: a_goal.filter(|s| !s.is_empty()),
                summary: format!("{metric} = {value} ({source})"),
                details: json!({
                    "metric": metric,
                    "value": value,
                    "source": source,
                    "action": action,
                    "horizon_s": horizon_s,
                    "unexplained": unexplained,
                }),
            });
        }
    }

    // 6. Waiting strategist proposals (`state = 'staged'`).
    for prop in list_proposals(ledger, goal_id, Some("staged"))? {
        if since_dt.is_some_and(|dt| timestamp_is_before(&prop.created_at, dt)) {
            continue;
        }
        let stmt_preview = prop
            .payload
            .get("statement")
            .and_then(Value::as_str)
            .or(prop.question.as_deref())
            .unwrap_or("");
        items.push(FeedItem {
            ts: prop.created_at.clone(),
            kind: "proposal_waiting".to_string(),
            record_id: prop.id.clone(),
            goal_id: Some(prop.goal.clone()),
            summary: format!(
                "{} proposal awaiting owner confirmation: {stmt_preview}",
                prop.action
            ),
            details: json!({
                "action": prop.action,
                "state": prop.state,
                "payload": prop.payload,
                "question": prop.question,
                "run": prop.run,
            }),
        });
    }

    // Sort chronologically (`ts ASC`, then `record_id ASC` for determinism).
    items.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.record_id.cmp(&b.record_id)));

    Ok(TeamFeed {
        goal_id: goal_id.map(ToString::to_string),
        since_ts: since_ts.map(ToString::to_string),
        items,
        withheld_embargoed,
    })
}

// ---------------------------------------------------------------------------
// Internal parsing & matching helpers
// ---------------------------------------------------------------------------

fn normalize_text(s: &str) -> String {
    s.split_whitespace()
        .map(|w| w.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

fn split_id(id: &str) -> Option<(&str, u64)> {
    let pos = id.find(|c: char| c.is_ascii_digit())?;
    if pos == 0 {
        return None;
    }
    let prefix = &id[..pos];
    let rest = &id[pos..];
    if !prefix.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    let n = rest.parse::<u64>().ok()?;
    Some((prefix, n))
}

fn is_record_id(token: &str) -> bool {
    split_id(token).is_some()
}

fn collect_known_hashes(ledger: &Ledger) -> Result<BTreeSet<String>> {
    let mut set = BTreeSet::new();
    for sql in [
        "SELECT commit_hash FROM base",
        "SELECT commit_hash FROM artifact",
        "SELECT hash FROM artifact",
        "SELECT commit_hash FROM leg WHERE commit_hash IS NOT NULL",
        "SELECT base_commit FROM leg",
        "SELECT tree FROM public_item",
        "SELECT parent FROM public_item WHERE parent IS NOT NULL",
    ] {
        let mut stmt = ledger.connection().prepare(sql)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let h: String = r.get(0)?;
            if !h.is_empty() {
                set.insert(h);
            }
        }
    }
    Ok(set)
}

fn extract_numbers_in_line(line: &str, known_hashes: &BTreeSet<String>) -> Vec<ExtractedNumber> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // Skip bracketed citation blocks like `[c88, measured]` or `[v44, observed, leading]`.
        if bytes[i] == b'[' {
            if let Some(close_rel) = line[i + 1..].find(']') {
                let inside = &line[i + 1..i + 1 + close_rel];
                if inside.split(',').map(str::trim).all(|t| {
                    is_record_id(t)
                        || matches!(
                            t,
                            "measured"
                                | "derived"
                                | "read"
                                | "guessed"
                                | "observed"
                                | "graded"
                                | "owner"
                                | "outcome"
                                | "leading"
                                | "local"
                        )
                }) {
                    i = i + 1 + close_rel + 1;
                    continue;
                }
            }
        }

        let b = bytes[i];
        let prev_is_boundary = i == 0 || is_number_prefix_boundary(bytes[i - 1]);
        let prev_is_underscore = i > 0 && bytes[i - 1] == b'_';

        let is_signed_leading_dot = (b == b'+' || b == b'-')
            && i + 2 < len
            && bytes[i + 1] == b'.'
            && bytes[i + 2].is_ascii_digit()
            && (prev_is_boundary || prev_is_underscore);
        let is_plain_leading_dot = b == b'.'
            && i + 1 < len
            && bytes[i + 1].is_ascii_digit()
            && (prev_is_boundary || prev_is_underscore);
        let is_signed_digit = (b == b'+' || b == b'-')
            && i + 1 < len
            && bytes[i + 1].is_ascii_digit()
            && (prev_is_boundary || prev_is_underscore);
        let is_plain_digit = b.is_ascii_digit() && (prev_is_boundary || prev_is_underscore);

        if is_signed_leading_dot || is_plain_leading_dot || is_signed_digit || is_plain_digit {
            let start = i;
            let is_signed = b == b'+' || b == b'-';
            if is_signed {
                i += 1;
            }
            let digits_start = i;
            let mut has_dot = false;
            if i < len && bytes[i] == b'.' {
                has_dot = true;
                i += 1;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            } else {
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i + 1 < len && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                    has_dot = true;
                    i += 1;
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }

            if !is_signed && !has_dot && !prev_is_underscore {
                let mut hex_end = digits_start;
                while hex_end < len && bytes[hex_end].is_ascii_alphanumeric() {
                    hex_end += 1;
                }
                let full_tok = &line[digits_start..hex_end];
                if is_exempt_hex_hash(full_tok, known_hashes) {
                    i = hex_end;
                    continue;
                }
            }

            let mut has_exp = false;
            if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
                let mut exp_pos = i + 1;
                if exp_pos < len && (bytes[exp_pos] == b'+' || bytes[exp_pos] == b'-') {
                    exp_pos += 1;
                }
                let exp_digits_start = exp_pos;
                while exp_pos < len && bytes[exp_pos].is_ascii_digit() {
                    exp_pos += 1;
                }
                if exp_pos > exp_digits_start {
                    has_exp = true;
                    i = exp_pos;
                }
            }
            let num_end = i;

            let mut word_end = num_end;
            while word_end < len && bytes[word_end].is_ascii_alphanumeric() {
                word_end += 1;
            }
            let has_trailing_alpha = word_end > num_end;

            if prev_is_underscore && !has_dot && !has_exp {
                i = word_end;
                continue;
            }

            let raw = &line[start..num_end];
            if !is_signed
                && !has_dot
                && !has_exp
                && !has_trailing_alpha
                && is_commit_hash_context(line, start, raw, known_hashes)
            {
                continue;
            }

            if let Ok(val) = raw.parse::<f64>() {
                if !val.is_nan() {
                    out.push(ExtractedNumber {
                        raw: raw.to_string(),
                        value: val,
                        start,
                        end: num_end,
                    });
                }
            }
            continue;
        }

        i += 1;
    }

    out
}

fn is_number_prefix_boundary(b: u8) -> bool {
    !(b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
}

fn is_exempt_hex_hash(token: &str, known_hashes: &BTreeSet<String>) -> bool {
    if token.len() < 4 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let has_digit = token.bytes().any(|b| b.is_ascii_digit());
    let has_hex_letter = token
        .bytes()
        .any(|b| matches!(b, b'a'..=b'f' | b'A'..=b'F'));
    if !(has_digit && has_hex_letter) {
        return false;
    }
    if token.len() == 40 || token.len() == 64 {
        return true;
    }
    if known_hashes.contains(token) {
        return true;
    }
    token.len() >= 7 && known_hashes.iter().any(|h| h.starts_with(token))
}

fn is_commit_hash_context(
    line: &str,
    start: usize,
    raw: &str,
    known_hashes: &BTreeSet<String>,
) -> bool {
    if raw.len() == 40 || raw.len() == 64 {
        return true;
    }
    if raw.len() < 4 || !known_hashes.contains(raw) {
        return false;
    }
    let before = line[..start].trim_end();
    before.ends_with(" at")
        || before.ends_with("commit")
        || before.ends_with("base")
        || before.ends_with("hash")
}

fn text_contains_number(text: &str, target: f64) -> bool {
    let empty = BTreeSet::new();
    for line in text.lines() {
        for num in extract_numbers_in_line(line, &empty) {
            if approx_eq(num.value, target) {
                return true;
            }
        }
    }
    false
}

fn json_contains_number(val: &Value, target: f64) -> bool {
    match val {
        Value::Number(n) => n.as_f64().is_some_and(|v| approx_eq(v, target)),
        Value::String(s) => text_contains_number(s, target),
        Value::Array(arr) => arr.iter().any(|item| json_contains_number(item, target)),
        Value::Object(map) => map.values().any(|v| json_contains_number(v, target)),
        Value::Null | Value::Bool(_) => false,
    }
}

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * (1.0 + a.abs().max(b.abs()))
}
