//! Read-only Mission Control snapshot loader backed by the real `hx_core::Ledger`,
//! `hx_bench::morning::read_status_view`, `hx_core::build_team_feed`, and `hx_release`.
//!
//! Strict invariants:
//! - Embargoed legs/claims are NEVER exposed in `team_feed` (delegated strictly to `build_team_feed`).
//! - Blind A/B rating pairs strip ALL lineage, model, family, and source metadata before reaching UI.
//! - Debrief transcripts stay scoped strictly to their leg's 1-on-1 studio and never leak into feed/strategist.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::Utc;
use hx_bench::debrief::DebriefTranscriptLine;
use hx_bench::doctor::{
    load_attest_store_from_ledger, run_doctor, DoctorConfig, DoctorItemSpec, Provider, DOCTOR_ITEMS,
};
use hx_bench::morning::{read_status_view, StatusView};
use hx_core::{
    build_hard_ledger_header, build_team_feed, effective_strategist_mode, is_strategist_enabled,
    list_proposals, load_charter, HardLedgerHeader, Ledger, ProposalRecord, StrategistMode,
    TeamFeed,
};
use hx_judge::SplitMix64;
use hx_release::actuator::{list_actions, ActionRecord};
use hx_release::controller::{load_release, ReleaseRecord};
use hx_release::rule::decide_d39;
use rusqlite::OptionalExtension;
use serde_json::Value;

/// One blind A/B pair presented to the owner in Decisions -> Blind A/B Rate.
///
/// By construction holds ZERO lineage, model, family, author, or score labels!
#[derive(Debug, Clone)]
pub struct BlindRatePair {
    pub set_id: String,
    pub pair_id: String,
    pub use_kind: String,
    /// Candidate A shown on the left (blind text only).
    pub left_text: String,
    /// Candidate B shown on the right (blind text only).
    pub right_text: String,
    /// Internal orientation flag used solely to translate `"left"`/`"right"` back to `"a"`/`"b"`.
    pub left_is_a: bool,
}

/// Pending approval item (either an external action or a staged release tree).
#[derive(Debug, Clone)]
pub enum PendingApproval {
    Action(ActionRecord),
    Release(ReleaseRecord),
}

impl PendingApproval {
    pub fn id(&self) -> &str {
        match self {
            Self::Action(a) => &a.id,
            Self::Release(r) => &r.id,
        }
    }

    pub fn kind_label(&self) -> &str {
        match self {
            Self::Action(_) => "action",
            Self::Release(_) => "release",
        }
    }

    pub fn state_label(&self) -> &str {
        match self {
            Self::Action(a) => a.state.as_str(),
            Self::Release(r) => r.state.as_str(),
        }
    }
}

/// Summary of one verdict for a leg in the Debrief Studio.
#[derive(Debug, Clone)]
pub struct LegVerdictRow {
    pub id: String,
    pub series: String,
    pub outcome: String,
    pub mean: f64,
    pub se: f64,
    pub jobs_used: i64,
    pub origin: String,
}

/// Fleet roster entry for View 5 (`Legs & Debrief`).
#[derive(Debug, Clone)]
pub struct LegSummary {
    pub id: String,
    pub question_id: Option<String>,
    pub question_statement: String,
    pub family: String,
    pub provider: String,
    pub model: String,
    pub state: String,
    pub unsteered: bool,
    pub embargoed: bool,
    pub end_class: Option<String>,
    pub commit_hash: Option<String>,
    pub base_commit: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub latest_delta: Option<f64>,
    pub latest_se: Option<f64>,
    pub latest_outcome: Option<String>,
    pub brief_md: String,
    pub diff_preview: String,
    pub verdicts: Vec<LegVerdictRow>,
    pub debrief_history: Vec<DebriefTranscriptLine>,
}

/// One message bubble in the `[4] Strategist` conversation timeline.
#[derive(Debug, Clone)]
pub struct StrategistBubble {
    pub role: String, // "owner" | "strategist"
    pub ts: String,
    pub run_id: Option<String>,
    pub text: String,
    pub cited_ids: Vec<String>,
}

/// Row for one `D-01..D-25` item in the System Doctor grid.
#[derive(Debug, Clone)]
pub struct DoctorGridRow {
    pub id: String,
    pub blocking_m1: bool,
    pub owner_attested: bool,
    pub summary: String,
    /// Per-provider answer (`"yes"`, `"no"`, `"unknown"`, or `"—"` if not applicable).
    pub claude: String,
    pub codex: String,
    pub agy: String,
}

/// Complete read-only Mission Control snapshot loaded from `$HX_HOME`.
#[derive(Debug, Clone)]
pub struct MissionSnapshot {
    pub initialized: bool,
    pub status: Option<StatusView>,
    pub active_goal_id: Option<String>,
    pub active_goal_statement: Option<String>,
    pub active_goal_state: Option<String>,
    pub d39_recommendation: Option<(String, String)>,
    pub gain_trajectory: Vec<f64>,
    pub team_feed: TeamFeed,
    pub waiting_proposals: Vec<ProposalRecord>,
    pub all_proposals: Vec<ProposalRecord>,
    pub approvals: Vec<PendingApproval>,
    pub blind_pairs: Vec<BlindRatePair>,
    pub owner_rating_minutes_used: f64,
    pub owner_rating_minutes_budget: f64,
    pub hard_header: Option<HardLedgerHeader>,
    pub strategist_enabled: bool,
    pub strategist_mode: StrategistMode,
    pub strategist_provider: String,
    pub strategist_notebook: Option<String>,
    pub strategist_unsteered_lane: Option<String>,
    pub strategist_history: Vec<StrategistBubble>,
    pub legs: Vec<LegSummary>,
    pub doctor_rows: Vec<DoctorGridRow>,
    pub last_error: Option<String>,
}

impl MissionSnapshot {
    pub fn empty() -> Self {
        Self {
            initialized: false,
            status: None,
            active_goal_id: None,
            active_goal_statement: None,
            active_goal_state: None,
            d39_recommendation: None,
            gain_trajectory: Vec::new(),
            team_feed: TeamFeed {
                goal_id: None,
                since_ts: None,
                items: Vec::new(),
                withheld_embargoed: 0,
            },
            waiting_proposals: Vec::new(),
            all_proposals: Vec::new(),
            approvals: Vec::new(),
            blind_pairs: Vec::new(),
            owner_rating_minutes_used: 0.0,
            owner_rating_minutes_budget: 30.0,
            hard_header: None,
            strategist_enabled: false,
            strategist_mode: StrategistMode::Propose,
            strategist_provider: "claude".to_string(),
            strategist_notebook: None,
            strategist_unsteered_lane: None,
            strategist_history: Vec::new(),
            legs: Vec::new(),
            doctor_rows: default_doctor_grid(),
            last_error: None,
        }
    }
}

/// Checks whether `$HX_HOME` has an initialized ledger (`ledger/events.jsonl` or `ledger/view.sqlite`).
pub fn is_home_initialized(home: &Path) -> bool {
    let ledger_dir = home.join("ledger");
    ledger_dir.join("events.jsonl").exists() || ledger_dir.join("view.sqlite").exists()
}

/// Loads a fresh [`MissionSnapshot`] strictly from `$HX_HOME` without calling any live vendor tool.
pub fn load_snapshot(home: &Path) -> MissionSnapshot {
    if !is_home_initialized(home) {
        return MissionSnapshot::empty();
    }

    let now = Utc::now();
    let status = match read_status_view(home, now) {
        Ok(s) => Some(s),
        Err(err) => {
            let mut empty = MissionSnapshot::empty();
            empty.last_error = Some(format!("status read failed: {err}"));
            return empty;
        }
    };

    let ledger = match Ledger::open(home) {
        Ok(l) => l,
        Err(err) => {
            let mut snap = MissionSnapshot::empty();
            snap.initialized = true;
            snap.status = status;
            snap.last_error = Some(format!("ledger open failed: {err}"));
            return snap;
        }
    };

    // Active goal selection (latest recorded goal).
    let active_goal_id: Option<String> = ledger
        .connection()
        .query_row(
            "SELECT id FROM goal ORDER BY created_at DESC, id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None);

    let (
        active_goal_statement,
        active_goal_state,
        strategist_enabled,
        strategist_mode,
        strategist_provider,
        owner_rating_minutes_budget,
    ) = if let Some(ref gid) = active_goal_id {
        match load_charter(&ledger, gid) {
            Ok((gstate, charter, _, _)) => {
                let enabled = is_strategist_enabled(&ledger, gid).unwrap_or(false);
                let mode = effective_strategist_mode(&ledger, gid, &charter)
                    .unwrap_or(StrategistMode::Propose);
                let provider = charter
                    .strategist
                    .provider
                    .clone()
                    .unwrap_or_else(|| "claude".to_string());
                let budget_mins = charter.budget.owner_minutes_per_week.unwrap_or(30.0);
                (
                    Some(charter.goal.statement),
                    Some(gstate.as_str().to_string()),
                    enabled,
                    mode,
                    provider,
                    budget_mins,
                )
            }
            Err(_) => (
                None,
                None,
                false,
                StrategistMode::Propose,
                "claude".to_string(),
                30.0,
            ),
        }
    } else {
        (
            None,
            None,
            false,
            StrategistMode::Propose,
            "claude".to_string(),
            30.0,
        )
    };

    // D39 recommendation from current chance.
    let d39_recommendation = status.as_ref().and_then(|s| s.chance.as_ref()).map(|ch| {
        let (rec, reason) = decide_d39(ch.p_now, (ch.p_now + 0.08).min(0.98), 0.015, 4.0);
        (rec.as_str().to_string(), reason)
    });

    // Gain trajectory sparkline from accepted/confirmed verdicts + stack pieces.
    let gain_trajectory = load_gain_trajectory(&ledger);

    // Team feed (strictly honors embargo hiding!).
    let team_feed = build_team_feed(&ledger, None, None).unwrap_or(TeamFeed {
        goal_id: None,
        since_ts: None,
        items: Vec::new(),
        withheld_embargoed: 0,
    });

    // Proposals (waiting and all).
    let waiting_proposals = list_proposals(&ledger, None, Some("staged")).unwrap_or_default();
    let all_proposals = list_proposals(&ledger, None, None).unwrap_or_default();

    // Pending approvals (actions + releases).
    let approvals = load_pending_approvals(&ledger);

    // Blind A/B pairs (strictly stripped of lineage/model/source!).
    let (blind_pairs, owner_rating_minutes_used) = load_blind_pairs_and_minutes(&ledger);

    // Hard ledger truth header & strategist state.
    let hard_header = active_goal_id
        .as_deref()
        .and_then(|gid| build_hard_ledger_header(&ledger, gid).ok());

    let strategist_notebook = active_goal_id.as_deref().and_then(|gid| {
        let val = ledger.get_state(&format!("strategist_note:{gid}")).ok()??;
        let hash = val.get("notebook").and_then(Value::as_str)?;
        let bytes = ledger.read_blob(hash).ok()?;
        String::from_utf8(bytes).ok()
    });

    let strategist_unsteered_lane = active_goal_id
        .as_deref()
        .and_then(|gid| ledger.get_state(&format!("unsteered_lane:{gid}")).ok()?)
        .and_then(|v| {
            v.get("lane_id")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .or_else(|| {
            // Check if any active/open/closed unsteered question exists.
            ledger
                .connection()
                .query_row(
                    "SELECT id FROM question WHERE unsteered = 1 ORDER BY created_at DESC LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .unwrap_or(None)
                .map(|qid| format!("protected:{qid}"))
        });

    let strategist_history = active_goal_id
        .as_deref()
        .map(|gid| load_strategist_history(&ledger, gid))
        .unwrap_or_default();

    // Legs roster + debrief studio data.
    let legs = load_legs_roster(&ledger);

    // Doctor D-01..D-25 grid (from recorded ledger doctor state, falling back to offline no-PATH check).
    let doctor_rows = load_doctor_grid(&ledger);

    MissionSnapshot {
        initialized: true,
        status,
        active_goal_id,
        active_goal_statement,
        active_goal_state,
        d39_recommendation,
        gain_trajectory,
        team_feed,
        waiting_proposals,
        all_proposals,
        approvals,
        blind_pairs,
        owner_rating_minutes_used,
        owner_rating_minutes_budget,
        hard_header,
        strategist_enabled,
        strategist_mode,
        strategist_provider,
        strategist_notebook,
        strategist_unsteered_lane,
        strategist_history,
        legs,
        doctor_rows,
        last_error: None,
    }
}

fn load_gain_trajectory(ledger: &Ledger) -> Vec<f64> {
    let mut vals = Vec::new();
    let Ok(mut stmt) = ledger.connection().prepare(
        "SELECT mean FROM verdict WHERE outcome IN ('accepted', 'rider', 'level') \
         ORDER BY at ASC, id ASC",
    ) else {
        return vals;
    };
    let mut cum = 0.0f64;
    if let Ok(rows) = stmt.query_map([], |r| r.get::<_, f64>(0)) {
        for r in rows.flatten() {
            cum += r;
            vals.push(cum);
        }
    }
    vals
}

fn load_pending_approvals(ledger: &Ledger) -> Vec<PendingApproval> {
    let mut out = Vec::new();
    if let Ok(actions) = list_actions(ledger, None, None) {
        for a in actions {
            if matches!(
                a.state,
                hx_release::actuator::ActionState::Staged
                    | hx_release::actuator::ActionState::Approved
            ) {
                out.push(PendingApproval::Action(a));
            }
        }
    }
    if let Ok(mut stmt) = ledger.connection().prepare(
        "SELECT id FROM release WHERE state IN ('staged', 'approved') ORDER BY changed_at DESC, id DESC",
    ) {
        if let Ok(ids) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            for id in ids.flatten() {
                if let Ok(Some(rel)) = load_release(ledger, &id) {
                    out.push(PendingApproval::Release(rel));
                }
            }
        }
    }
    out
}

fn load_blind_pairs_and_minutes(ledger: &Ledger) -> (Vec<BlindRatePair>, f64) {
    let conn = ledger.connection();
    // Sum rated seconds from rating.recorded events (last 7 days approximation: all ratings in ledger).
    let rated_pairs: BTreeSet<(String, String)> = {
        let mut set = BTreeSet::new();
        if let Ok(mut stmt) = conn.prepare("SELECT set_id, pair FROM rating") {
            if let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            {
                for row in rows.flatten() {
                    set.insert(row);
                }
            }
        }
        set
    };
    let minutes_used = (rated_pairs.len() as f64) * 1.5;

    // Load latest anchor_set blob for blind candidate texts.
    let anchor_row: Option<(String, String)> = conn
        .query_row(
            "SELECT id, set_hash FROM anchor_set ORDER BY at DESC, id DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap_or(None);

    let Some((set_id, set_hash)) = anchor_row else {
        return (Vec::new(), minutes_used);
    };
    let Ok(bytes) = ledger.read_blob(&set_hash) else {
        return (Vec::new(), minutes_used);
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return (Vec::new(), minutes_used);
    };

    // Extract ONLY item id -> blind text (explicitly ignore source/lineage/meta!).
    let mut text_by_id: BTreeMap<String, String> = BTreeMap::new();
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        for it in items {
            if let (Some(id), Some(txt)) = (
                it.get("id").and_then(Value::as_str),
                it.get("text").and_then(Value::as_str),
            ) {
                text_by_id.insert(id.to_string(), txt.to_string());
            }
        }
    }

    let mut pairs = Vec::new();
    let mut rng = SplitMix64::new(0x5241_5445_u64);
    if let Some(raw_pairs) = val.get("pairs").and_then(Value::as_array) {
        for p in raw_pairs {
            let Some(pid) = p.get("id").and_then(Value::as_str) else {
                continue;
            };
            if rated_pairs.contains(&(set_id.clone(), pid.to_string())) {
                continue;
            }
            let Some(a_id) = p.get("a").and_then(Value::as_str) else {
                continue;
            };
            let Some(b_id) = p.get("b").and_then(Value::as_str) else {
                continue;
            };
            let use_kind = p
                .get("use_kind")
                .or_else(|| p.get("use"))
                .and_then(Value::as_str)
                .unwrap_or("test")
                .to_string();
            let (Some(ta), Some(tb)) = (text_by_id.get(a_id), text_by_id.get(b_id)) else {
                continue;
            };
            let left_is_a = (rng.next_u64() & 1) == 0;
            let (left_text, right_text) = if left_is_a {
                (ta.clone(), tb.clone())
            } else {
                (tb.clone(), ta.clone())
            };
            pairs.push(BlindRatePair {
                set_id: set_id.clone(),
                pair_id: pid.to_string(),
                use_kind,
                left_text,
                right_text,
                left_is_a,
            });
        }
    }

    (pairs, minutes_used)
}

fn load_strategist_history(ledger: &Ledger, goal_id: &str) -> Vec<StrategistBubble> {
    let mut bubbles = Vec::new();
    let Ok(mut stmt) = ledger.connection().prepare(
        "SELECT id, trigger, digest_hash, started_at \
         FROM strategist_run WHERE goal = ?1 \
         ORDER BY started_at ASC, id ASC",
    ) else {
        return bubbles;
    };
    let rows: Vec<(String, String, Option<String>, String)> = stmt
        .query_map([goal_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .ok()
        .map(|it| it.flatten().collect())
        .unwrap_or_default();

    for (run_id, trigger, digest_hash, started_at) in rows {
        if let Some(dh) = digest_hash {
            if let Ok(bytes) = ledger.read_blob(&dh) {
                if let Ok(full_text) = String::from_utf8(bytes) {
                    // Strip immutable header lines from bubble text since header is pinned at top!
                    let body = strip_hard_header(&full_text);
                    let cited_ids = extract_cited_ids(&body);
                    if !body.trim().is_empty() {
                        bubbles.push(StrategistBubble {
                            role: "strategist".to_string(),
                            ts: started_at,
                            run_id: Some(format!("{run_id} ({trigger})")),
                            text: body,
                            cited_ids,
                        });
                    }
                }
            }
        }
    }
    bubbles
}

fn strip_hard_header(text: &str) -> String {
    let mut out = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == hx_core::HARD_HEADER_BEGIN {
            inside = true;
            continue;
        }
        if trimmed == hx_core::HARD_HEADER_END {
            inside = false;
            continue;
        }
        if !inside {
            out.push(line);
        }
    }
    out.join("\n").trim().to_string()
}

pub fn extract_cited_ids(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut seen = BTreeSet::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        if let Some(close) = after.find(']') {
            let inside = &after[..close];
            for part in inside.split(',') {
                let tok = part.trim();
                if is_citation_id(tok) && seen.insert(tok.to_string()) {
                    ids.push(tok.to_string());
                }
            }
            rest = &after[close + 1..];
        } else {
            break;
        }
    }
    ids
}

fn is_citation_id(tok: &str) -> bool {
    let Some(pos) = tok.find(|c: char| c.is_ascii_digit()) else {
        return false;
    };
    if pos == 0 {
        return false;
    }
    let prefix = &tok[..pos];
    let digits = &tok[pos..];
    matches!(
        prefix,
        "v" | "c" | "l" | "q" | "p" | "b" | "x" | "g" | "k" | "m" | "o" | "pr" | "sr" | "a" | "r"
    ) && digits.bytes().all(|b| b.is_ascii_digit())
}

fn load_legs_roster(ledger: &Ledger) -> Vec<LegSummary> {
    let conn = ledger.connection();
    let mut out = Vec::new();
    let Ok(mut stmt) = conn.prepare(
        "SELECT l.id, l.question, COALESCE(q.statement, ''), COALESCE(q.unsteered, 0), \
                l.family, l.provider, l.model, l.state, l.end_class, l.commit_hash, \
                l.base_commit, l.brief_hash, l.result_hash, l.started_at, l.ended_at \
         FROM leg l \
         LEFT JOIN question q ON l.question = q.id \
         WHERE l.purpose = 'work' \
         ORDER BY CASE WHEN l.state IN ('running','starting') THEN 0 ELSE 1 END, \
                  l.started_at DESC, l.id DESC",
    ) else {
        return out;
    };

    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        String,
        Option<String>,
        String,
        i64,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        String,
        Option<String>,
        String,
        Option<String>,
    )> = stmt
        .query_map([], |r| {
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
                r.get(10)?,
                r.get(11)?,
                r.get(12)?,
                r.get(13)?,
                r.get(14)?,
            ))
        })
        .ok()
        .map(|it| it.flatten().collect())
        .unwrap_or_default();

    for (
        id,
        question_id,
        question_statement,
        unsteered_i,
        family,
        provider,
        model,
        state,
        end_class,
        commit_hash,
        base_commit,
        brief_hash,
        result_hash,
        started_at,
        ended_at,
    ) in rows
    {
        let embargoed: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM claim WHERE leg = ?1 AND embargo IS NOT NULL AND withdrawn = 0)",
                [&id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            != 0;

        let brief_md = if !brief_hash.is_empty() {
            ledger
                .read_blob(&brief_hash)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_else(|| "(brief blob unavailable)".to_string())
        } else {
            "(no brief recorded)".to_string()
        };

        // Load non-exploit verdicts for this leg.
        let mut verdicts = Vec::new();
        if let Ok(mut vstmt) = conn.prepare(
            "SELECT v.id, v.series, v.outcome, v.mean, v.se, v.jobs_used, v.origin \
             FROM verdict v JOIN series s ON v.series = s.id \
             WHERE s.leg = ?1 AND s.use <> 'exploit' \
             ORDER BY v.at DESC, v.id DESC",
        ) {
            if let Ok(vrows) = vstmt.query_map([&id], |r| {
                Ok(LegVerdictRow {
                    id: r.get(0)?,
                    series: r.get(1)?,
                    outcome: r.get(2)?,
                    mean: r.get(3)?,
                    se: r.get(4)?,
                    jobs_used: r.get(5)?,
                    origin: r.get(6)?,
                })
            }) {
                for vr in vrows.flatten() {
                    verdicts.push(vr);
                }
            }
        }

        let (latest_delta, latest_se, latest_outcome) = verdicts
            .first()
            .map(|v| (Some(v.mean), Some(v.se), Some(v.outcome.clone())))
            .unwrap_or((None, None, None));

        // Load isolated debrief transcript history for this leg ONLY.
        let debrief_history = load_leg_debrief_history(ledger, &id);

        let diff_preview = build_leg_snapshot_metadata(
            ledger,
            &base_commit,
            commit_hash.as_deref(),
            end_class.as_deref(),
            result_hash.as_deref(),
            embargoed,
        );

        out.push(LegSummary {
            id,
            question_id,
            question_statement,
            family,
            provider,
            model,
            state,
            unsteered: unsteered_i != 0,
            embargoed,
            end_class,
            commit_hash,
            base_commit,
            started_at,
            ended_at,
            latest_delta,
            latest_se,
            latest_outcome,
            brief_md,
            diff_preview,
            verdicts,
            debrief_history,
        });
    }

    out
}

fn build_leg_snapshot_metadata(
    ledger: &Ledger,
    base_commit: &str,
    commit_hash: Option<&str>,
    end_class: Option<&str>,
    result_hash: Option<&str>,
    embargoed: bool,
) -> String {
    let mut lines = Vec::new();
    let base_short = if base_commit.is_empty() {
        "none"
    } else {
        &base_commit[..base_commit.len().min(12)]
    };
    let snap_short = match commit_hash.filter(|s| !s.is_empty()) {
        Some(c) => &c[..c.len().min(12)],
        None => "none",
    };
    lines.push(format!("Base Commit:     {base_short}"));
    lines.push(format!("Snapshot Commit: {snap_short}"));
    lines.push(format!(
        "End Class:       {}",
        end_class.unwrap_or("in-flight / none")
    ));
    lines.push(String::new());

    if embargoed {
        lines.push("Result Metadata: [EMBARGOED — withheld until embargo lifts]".to_string());
    } else if let Some(rh) = result_hash.filter(|s| !s.is_empty()) {
        if let Ok(bytes) = ledger.read_blob(rh) {
            if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(ans) = val.get("answer").and_then(Value::as_str) {
                    lines.push(format!("Answer:   {ans}"));
                }
                if let Some(sum) = val.get("summary").and_then(Value::as_str) {
                    lines.push(format!("Summary:  {sum}"));
                }
                if let Some(ev) = val.get("evidence").and_then(Value::as_array) {
                    let ids: Vec<&str> = ev.iter().filter_map(Value::as_str).collect();
                    if !ids.is_empty() {
                        lines.push(format!("Evidence: {}", ids.join(", ")));
                    }
                }
                if let Some(cards) = val.get("cards").and_then(Value::as_array) {
                    if !cards.is_empty() {
                        lines.push(format!("Cards:    {} recorded", cards.len()));
                    }
                }
            }
        }
    } else {
        lines.push("Result Metadata: (no result.json recorded yet)".to_string());
    }

    lines.push(String::new());
    lines.push(
        "Note: Full git diff is read-only from the leg's snapshot commit in source.git."
            .to_string(),
    );
    lines.join("\n")
}

fn load_leg_debrief_history(ledger: &Ledger, leg_id: &str) -> Vec<DebriefTranscriptLine> {
    let mut out = Vec::new();
    let Ok(mut stmt) = ledger.connection().prepare(
        "SELECT transcript_hash FROM debrief WHERE leg = ?1 ORDER BY started_at ASC, id ASC",
    ) else {
        return out;
    };
    let hashes: Vec<String> = stmt
        .query_map([leg_id], |r| r.get(0))
        .ok()
        .map(|it| it.flatten().collect())
        .unwrap_or_default();

    for h in hashes {
        if let Ok(bytes) = ledger.read_blob(&h) {
            if let Ok(text) = String::from_utf8(bytes) {
                for line in text.lines() {
                    if let Ok(entry) = serde_json::from_str::<DebriefTranscriptLine>(line) {
                        out.push(entry);
                    }
                }
            }
        }
    }
    out
}

fn load_doctor_grid(ledger: &Ledger) -> Vec<DoctorGridRow> {
    let mut recorded: BTreeMap<(String, String), String> = BTreeMap::new();
    if let Ok(mut stmt) = ledger
        .connection()
        .prepare("SELECT key, value FROM state WHERE key LIKE 'doctor:%'")
    {
        if let Ok(rows) =
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (k, v_str) in rows.flatten() {
                if let Some(rest) = k.strip_prefix("doctor:") {
                    if let Some((item, tool)) = rest.split_once(':') {
                        if let Ok(val) = serde_json::from_str::<Value>(&v_str) {
                            if let Some(ans) = val.get("answer").and_then(Value::as_str) {
                                recorded
                                    .insert((item.to_string(), tool.to_string()), ans.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    // If no doctor events were recorded yet, compute a safe offline report (allow_live=false, no PATH).
    if recorded.is_empty() {
        let attestations = load_attest_store_from_ledger(ledger).unwrap_or_default();
        let cfg = DoctorConfig {
            allow_live: false,
            search_paths: Vec::new(),
            tool_bins: BTreeMap::new(),
            ..DoctorConfig::default()
        };
        let report = run_doctor(&cfg, &attestations);
        for rec in &report.records {
            recorded.insert(
                (rec.item.clone(), rec.tool.as_str().to_string()),
                rec.answer.as_str().to_string(),
            );
        }
    }

    DOCTOR_ITEMS
        .iter()
        .map(|spec| build_doctor_row(spec, &recorded))
        .collect()
}

fn default_doctor_grid() -> Vec<DoctorGridRow> {
    let empty = BTreeMap::new();
    DOCTOR_ITEMS
        .iter()
        .map(|spec| build_doctor_row(spec, &empty))
        .collect()
}

fn build_doctor_row(
    spec: &DoctorItemSpec,
    recorded: &BTreeMap<(String, String), String>,
) -> DoctorGridRow {
    let lookup = |p: Provider| -> String {
        if !spec.tools.contains(&p) {
            "—".to_string()
        } else {
            recorded
                .get(&(spec.id.to_string(), p.as_str().to_string()))
                .cloned()
                .unwrap_or_else(|| "unknown".to_string())
        }
    };
    DoctorGridRow {
        id: spec.id.to_string(),
        blocking_m1: spec.blocking_m1,
        owner_attested: spec.owner_attested,
        summary: spec.summary.to_string(),
        claude: lookup(Provider::Claude),
        codex: lookup(Provider::Codex),
        agy: lookup(Provider::Agy),
    }
}
