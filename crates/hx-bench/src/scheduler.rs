//! Full 6-rule scheduler, priced-question ranking, D16/D17/D19 search guards,
//! stale-price build refusal, closure reopening, and D27 fleet sizing
//! (`docs/spec/05-work-lifecycle.md` §3 & §7, `docs/spec/07-quota.md` §9, M2-13).

use crate::common::{BenchError, Result};
use crate::stacks::{verify_question_price_not_stale, PRICE_IS_STALE};
use hx_adapters::types::{Clearance, ProviderKind};
use hx_core::{
    check_goal_start_gate, goal_for_new_question, goal_for_work, question_of_record, HxCoreError,
    Ledger, PrivacyClass, WorkGoal,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Ceiling threshold (in pack units) at which EVERY free cleared leg joins a priced question (`05 §3.3`).
pub const ALL_HANDS_CEILING_THRESHOLD: f64 = 3.0;

/// Minimum number of closed priced questions before switching from default capture ratio 1.0
/// and default expected card minutes to ledger-learned values (`05 §3.2`).
pub const MIN_CLOSED_FOR_LEARNED_RANKING: usize = 5;

/// Default planning job count per question before 5 closed questions exist (`05 §3.2`).
pub const DEFAULT_PLANNING_JOBS_PER_QUESTION: f64 = 4.3;

/// Default D16 leg count threshold before forcing a change of family, design, or question (`05 §3.4`).
pub const DEFAULT_D16_LIMIT: usize = 3;

/// D17 largest-pool lane D16 leg count threshold (`05 §3.4`).
pub const D17_D16_LIMIT: usize = 4;

/// D19 shared-fact threshold: 3 open questions resting on one fact trigger an independent probe
/// before a 4th starts (`05 §3.4`).
pub const D19_SHARED_FACT_THRESHOLD: usize = 3;

/// Default maximum card-requesting lanes (`05 §3.3`, D27).
pub const DEFAULT_MAX_CARD_LANES: usize = 2;

/// Default maximum fleet size (`07-quota.md` §9).
pub const DEFAULT_MAX_FLEET_LEGS: usize = 6;

/// Median job wait threshold (seconds) above which D27 removes a leg (`05 §3.3`: 30 minutes).
pub const DEFAULT_MEDIAN_WAIT_SHRINK_SECS: f64 = 30.0 * 60.0;

/// Scheduling rule that selected a leg (`02-data-model.md` §5.4 `leg.started.rule`, `05 §3.1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRule {
    /// Owner-pinned question (`hx pin`), always before rules 1..6.
    Pinned,
    /// Rule 1: new public piece with stated mechanism -> `lift` (within 30m, queue priority 3).
    Rule1Lift,
    /// Rule 2: new base -> port stack, stale prices, standing counters, one `account` BEFORE builds.
    Rule2NewBase,
    /// Rule 3: reopened closure -> `build` leg with closure attached, starting with one probe.
    Rule3Reopen,
    /// Rule 4: two kept pieces not yet stacked (if conflicting) or two unembargoed cards on one pool -> `combine`.
    Rule4Combine,
    /// Rule 5: priced question (ranked by ceiling * capture_ratio / expected_card_minutes).
    Rule5Priced,
    /// Rule 6: fewer than 3 priced questions open -> `account` on least recently examined subsystem.
    Rule6Account,
}

impl ScheduleRule {
    /// Value written to `leg.started.rule` (`1`..`6` or `"pin"`, `02-data-model.md` §5.4).
    pub fn as_ledger_value(self) -> Value {
        match self {
            Self::Pinned => json!("pin"),
            Self::Rule1Lift => json!(1),
            Self::Rule2NewBase => json!(2),
            Self::Rule3Reopen => json!(3),
            Self::Rule4Combine => json!(4),
            Self::Rule5Priced => json!(5),
            Self::Rule6Account => json!(6),
        }
    }

    pub fn number(self) -> Option<u8> {
        match self {
            Self::Pinned => None,
            Self::Rule1Lift => Some(1),
            Self::Rule2NewBase => Some(2),
            Self::Rule3Reopen => Some(3),
            Self::Rule4Combine => Some(4),
            Self::Rule5Priced => Some(5),
            Self::Rule6Account => Some(6),
        }
    }
}

/// D16 search-guard action applied when scheduling a question (`05-work-lifecycle.md` §3.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum D16Action {
    None,
    ChangeFamily { family: String },
    ChangeDesign { forbidden_forms: Vec<String> },
    MoveToNextQuestion,
    BlockPinned,
}

/// Availability & clearance snapshot of one provider/family for one scheduling pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderSlot {
    pub provider: ProviderKind,
    pub family: String,
    pub clearance: Clearance,
    pub active_sessions: usize,
    pub session_limit: usize,
    pub available: bool,
    pub quota_on_pace: bool,
}

impl ProviderSlot {
    pub fn free_sessions(&self) -> usize {
        if !self.available || self.active_sessions >= self.session_limit {
            0
        } else {
            self.session_limit - self.active_sessions
        }
    }

    pub fn allows_class(&self, class: PrivacyClass, sealed_to: Option<&str>) -> bool {
        match class {
            PrivacyClass::Open => true,
            PrivacyClass::Private => self.clearance >= Clearance::Private,
            PrivacyClass::Sealed => {
                self.clearance >= Clearance::Private
                    && sealed_to.is_some_and(|f| f.eq_ignore_ascii_case(&self.family))
            }
        }
    }
}

/// Static configuration for `Scheduler`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchedulerConfig {
    pub subsystems: Vec<String>,
    /// Pack's single-job length in minutes (used for `4.3 * job_length_minutes` prior).
    pub job_length_minutes: f64,
    pub max_card_requesting_lanes: usize,
    pub max_fleet_legs: usize,
    pub median_wait_shrink_secs: f64,
    pub all_hands_ceiling_units: f64,
    /// Leave out the questions that the start gate of their goal refuses (11 §13.4).
    pub require_charter: bool,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            subsystems: vec!["alpha".to_string(), "beta".to_string(), "gamma".to_string()],
            job_length_minutes: 7.5,
            max_card_requesting_lanes: DEFAULT_MAX_CARD_LANES,
            max_fleet_legs: DEFAULT_MAX_FLEET_LEGS,
            median_wait_shrink_secs: DEFAULT_MEDIAN_WAIT_SHRINK_SECS,
            all_hands_ceiling_units: ALL_HANDS_CEILING_THRESHOLD,
            require_charter: false,
        }
    }
}

/// Inputs for one scheduling pass.
#[derive(Debug, Clone)]
pub struct SchedulePassInput {
    pub providers: Vec<ProviderSlot>,
    /// Total target fleet size (e.g. 1 in M1, >= 2 in M2 to activate D17 lane).
    pub fleet_size: usize,
    /// Number of leg slots currently free to start on this pass.
    pub free_slots: usize,
    /// Number of currently running legs that already hold card-request permission.
    pub active_card_lanes: usize,
    /// Whether a leg is already occupying the D17 largest-pool lane.
    pub d17_lane_occupied: bool,
    /// Optional list of conflicting unstacked piece pairs `(piece_a, piece_b, family_a, family_b)`
    /// that require a `combine` leg (Rule 4).
    pub conflicting_piece_pairs: Vec<ConflictingPiecePair>,
}

/// Pair of kept pieces that conflicted during auto-stacking and require a `combine` leg.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictingPiecePair {
    pub piece_a: String,
    pub piece_b: String,
    pub family_a: Option<String>,
    pub family_b: Option<String>,
    pub class: PrivacyClass,
    #[serde(default)]
    pub sealed_to: Option<String>,
}

/// One concrete leg assignment produced by the scheduler.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledAssignment {
    pub question_id: String,
    pub kind: String,
    pub rule: ScheduleRule,
    pub provider: ProviderKind,
    pub family: String,
    pub class: PrivacyClass,
    pub can_request_card: bool,
    pub card_priority: u8,
    pub ceiling_minutes: u32,
    pub is_d17_largest_pool: bool,
    pub target_override: Option<f64>,
    pub d16_action: D16Action,
    pub forbidden_forms: Vec<String>,
    pub rank_score: Option<f64>,
    pub reason: String,
}

/// Record of a build refused due to a stale price (M2-T06c).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StalePriceRefusal {
    pub question_id: String,
    pub price_claim_id: String,
}

/// Full output of one scheduling pass.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SchedulePassOutput {
    pub assignments: Vec<ScheduledAssignment>,
    pub stale_price_refusals: Vec<StalePriceRefusal>,
    pub d19_probes_filed: Vec<String>,
    pub d16_blocked_questions: Vec<String>,
    pub combine_questions_filed: Vec<String>,
    pub account_questions_filed: Vec<String>,
    pub reopen_questions_filed: Vec<String>,
}

/// Computed ranking details for a priced question (`05-work-lifecycle.md` §3.2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RankedPricedQuestion {
    pub question_id: String,
    pub pool: Option<String>,
    pub price_id: String,
    pub measured_ceiling: f64,
    pub capture_ratio: f64,
    pub expected_card_minutes: f64,
    pub rank: f64,
}

/// Inputs for D27 fleet sizing (`05-work-lifecycle.md` §3.3, `07-quota.md` §9).
#[derive(Debug, Clone)]
pub struct FleetSizingInput {
    pub current_target_legs: usize,
    pub queued_or_ready_jobs: usize,
    pub waiting_priced_questions: usize,
    pub any_provider_quota_on_pace_with_spare_session: bool,
    /// Wait times (`wait_s`) of recent jobs asked for by legs (up to last 10 used).
    pub recent_job_waits_s: Vec<f64>,
    pub available_families: usize,
}

/// Fleet sizing decision (D27).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum FleetSizingDecision {
    AddLeg {
        new_target_legs: usize,
        max_card_lanes: usize,
        reason: String,
    },
    RemoveLeg {
        new_target_legs: usize,
        max_card_lanes: usize,
        median_wait_s: f64,
        reason: String,
    },
    Hold {
        target_legs: usize,
        max_card_lanes: usize,
        median_wait_s: Option<f64>,
        reason: String,
    },
}

/// The M2 6-rule scheduler with D16/D17/D19 search guards and D27 fleet sizing.
pub struct Scheduler {
    config: SchedulerConfig,
}

impl Scheduler {
    pub fn new(config: SchedulerConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &SchedulerConfig {
        &self.config
    }

    /// Evaluate the initial fleet sizing (D27: 1 per family, max 2 card-requesting lanes).
    pub fn initial_fleet_size(&self, available_families: usize) -> (usize, usize) {
        let legs = available_families.clamp(1, self.config.max_fleet_legs);
        let card_lanes = legs.min(self.config.max_card_requesting_lanes);
        (legs, card_lanes)
    }

    /// Evaluate D27 dynamic fleet sizing:
    /// - Remove a leg when median wait over the last 10 jobs > 30 minutes (1800 s).
    /// - Add a leg when queue is empty, priced questions wait, and quota is on pace.
    /// - Cap at `max_fleet_legs` (default 6) and `max_card_requesting_lanes` (default 2).
    pub fn evaluate_fleet_sizing(&self, input: &FleetSizingInput) -> FleetSizingDecision {
        let min_legs = 1usize;
        let max_legs = self.config.max_fleet_legs.max(1);
        let current = input.current_target_legs.clamp(min_legs, max_legs);

        // Take the last 10 jobs asked for by legs (`05-work-lifecycle.md` §3.3).
        let window_start = input.recent_job_waits_s.len().saturating_sub(10);
        let window = &input.recent_job_waits_s[window_start..];
        let median_wait_s = compute_median(window);

        if let Some(med) = median_wait_s {
            if med > self.config.median_wait_shrink_secs && current > min_legs {
                let next = current - 1;
                return FleetSizingDecision::RemoveLeg {
                    new_target_legs: next,
                    max_card_lanes: next.min(self.config.max_card_requesting_lanes),
                    median_wait_s: med,
                    reason: format!(
                        "median wait {:.1}s over last {} jobs exceeds {:.0}s",
                        med,
                        window.len(),
                        self.config.median_wait_shrink_secs
                    ),
                };
            }
        }

        if input.queued_or_ready_jobs == 0
            && input.waiting_priced_questions > 0
            && input.any_provider_quota_on_pace_with_spare_session
            && current < max_legs
        {
            let next = current + 1;
            return FleetSizingDecision::AddLeg {
                new_target_legs: next,
                max_card_lanes: next.min(self.config.max_card_requesting_lanes),
                reason: format!(
                    "queue empty, {} priced question(s) waiting, quota on pace",
                    input.waiting_priced_questions
                ),
            };
        }

        FleetSizingDecision::Hold {
            target_legs: current,
            max_card_lanes: current.min(self.config.max_card_requesting_lanes),
            median_wait_s,
            reason: "fleet size balanced".to_string(),
        }
    }

    /// Compute `(capture_ratio, expected_card_minutes)` from the ledger (`05-work-lifecycle.md` §3.2).
    ///
    /// - `capture_ratio`: mean `kept_gain / ceiling` over closed priced questions of `kind`;
    ///   defaults to `1.0` until at least 5 closed priced questions exist.
    /// - `expected_card_minutes`: mean card time (minutes) of closed questions of `kind`;
    ///   defaults to `4.3 * job_length_minutes` until 5 exist.
    pub fn learn_ranking_parameters(&self, ledger: &Ledger, kind: &str) -> Result<(f64, f64)> {
        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT q.id, c.value \
                 FROM question q \
                 JOIN claim c ON q.price = c.id \
                 WHERE q.kind = ?1 AND q.state = 'closed' AND c.value IS NOT NULL AND c.value > 0",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let closed_priced: Vec<(String, f64)> = stmt
            .query_map([kind], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let capture_ratio = if closed_priced.len() < MIN_CLOSED_FOR_LEARNED_RANKING {
            1.0
        } else {
            let mut sum_ratios = 0.0f64;
            for (qid, ceiling) in &closed_priced {
                // Best kept gain for this question from accepted verdicts (or pieces).
                let kept: f64 = ledger
                    .connection()
                    .query_row(
                        "SELECT COALESCE(MAX(v.mean), 0.0) \
                         FROM verdict v JOIN series s ON v.series = s.id \
                         WHERE s.question = ?1 AND v.outcome = 'accepted'",
                        [qid],
                        |r| r.get(0),
                    )
                    .unwrap_or(0.0);
                let kept_piece: f64 = ledger
                    .connection()
                    .query_row(
                        "SELECT COALESCE(MAX(value), 0.0) \
                         FROM piece WHERE question = ?1 AND state IN ('provisional','confirmed','released')",
                        [qid],
                        |r| r.get(0),
                    )
                    .unwrap_or(0.0);
                let best_kept = kept.max(kept_piece).max(0.0);
                sum_ratios += best_kept / *ceiling;
            }
            (sum_ratios / closed_priced.len() as f64).max(0.05)
        };

        // Expected card minutes across closed questions of `kind`.
        let mut cstmt = ledger
            .connection()
            .prepare(
                "SELECT q.id, COALESCE(SUM(j.held_s), 0.0) \
                 FROM question q \
                 LEFT JOIN series s ON s.question = q.id \
                 LEFT JOIN job j ON j.series = s.id AND j.held_s IS NOT NULL \
                 WHERE q.kind = ?1 AND q.state = 'closed' \
                 GROUP BY q.id",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let card_secs: Vec<f64> = cstmt
            .query_map([kind], |r| r.get::<_, f64>(1))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let positive_card_secs: Vec<f64> = card_secs.into_iter().filter(|&s| s > 0.0).collect();
        let expected_card_minutes = if positive_card_secs.len() < MIN_CLOSED_FOR_LEARNED_RANKING {
            (DEFAULT_PLANNING_JOBS_PER_QUESTION * self.config.job_length_minutes.max(0.1)).max(0.1)
        } else {
            let mean_s = positive_card_secs.iter().sum::<f64>() / positive_card_secs.len() as f64;
            (mean_s / 60.0).max(0.1)
        };

        Ok((capture_ratio, expected_card_minutes))
    }

    /// Rank all non-closed priced `build` questions with fresh (non-stale) measured prices
    /// by `measured_ceiling * capture_ratio / expected_card_minutes` (`05-work-lifecycle.md` §3.2).
    pub fn rank_priced_questions(&self, ledger: &Ledger) -> Result<Vec<RankedPricedQuestion>> {
        let (capture_ratio, expected_card_minutes) =
            self.learn_ranking_parameters(ledger, "build")?;

        let mut stmt = ledger
            .connection()
            .prepare(&format!(
                "SELECT q.id, q.pool, c.id, c.value \
                 FROM question q \
                 JOIN claim c ON q.price = c.id \
                 WHERE q.kind = 'build' AND q.state IN ('open', 'active', 'waiting') \
                   AND c.kind = 'price' AND c.origin = 'measured' \
                   AND NOT {PRICE_IS_STALE} AND c.withdrawn = 0 AND c.value IS NOT NULL",
            ))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let mut ranked: Vec<RankedPricedQuestion> = stmt
            .query_map([], |r| {
                let qid: String = r.get(0)?;
                let pool: Option<String> = r.get(1)?;
                let pid: String = r.get(2)?;
                let ceiling: f64 = r.get(3)?;
                let rank = ceiling * capture_ratio / expected_card_minutes;
                Ok(RankedPricedQuestion {
                    question_id: qid,
                    pool,
                    price_id: pid,
                    measured_ceiling: ceiling,
                    capture_ratio,
                    expected_card_minutes,
                    rank,
                })
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        ranked.sort_by(|a, b| {
            b.rank
                .total_cmp(&a.rank)
                .then_with(|| a.question_id.cmp(&b.question_id))
        });
        Ok(ranked)
    }

    /// Check if any new non-guessed fact (strictly newer than the closure) touches a closure's
    /// `depends_on` (or closure id) and file `origin = "reopen"` `build` questions for those
    /// closures (`05-work-lifecycle.md` §7.2).
    pub fn detect_and_file_reopenings(&self, ledger: &mut Ledger) -> Result<Vec<String>> {
        type ClosureRow = (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
            String,
            i64,
        );
        let closures: Vec<ClosureRow> = {
            let mut cstmt = ledger
                .connection()
                .prepare(
                    "SELECT id, form, pool, base, class, sealed_to, depends_on, added_at, rowid \
                     FROM claim \
                     WHERE kind = 'closure' AND withdrawn = 0 AND reopened_by IS NULL",
                )
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let rows = cstmt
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
                    ))
                })
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            rows
        };

        if closures.is_empty() {
            return Ok(Vec::new());
        }

        // Facts of origin `guessed` or under embargo reopen nothing (`05 §7.2`, `08 §1`).
        type FactRow = (
            String,
            Vec<String>,
            String,
            String,
            Option<String>,
            String,
            i64,
        );
        let facts: Vec<FactRow> = {
            let mut fstmt = ledger
                .connection()
                .prepare(
                    "SELECT id, evidence, statement, class, sealed_to, added_at, rowid \
                     FROM claim \
                     WHERE kind = 'fact' AND origin <> 'guessed' \
                       AND withdrawn = 0 AND embargo IS NULL \
                     ORDER BY added_at ASC, rowid ASC",
                )
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let rows = fstmt
                .query_map([], |r| {
                    let id: String = r.get(0)?;
                    let ev_str: String = r.get(1)?;
                    let stmt_str: String = r.get(2)?;
                    let class: String = r.get(3)?;
                    let sealed_to: Option<String> = r.get(4)?;
                    let added_at: String = r.get(5)?;
                    let rowid: i64 = r.get(6)?;
                    let ev: Vec<String> = serde_json::from_str(&ev_str).unwrap_or_default();
                    Ok((id, ev, stmt_str, class, sealed_to, added_at, rowid))
                })
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            rows
        };

        let latest_base = ledger.latest_base()?.map(|b| b.0);
        let mut filed = Vec::new();

        for (
            cid,
            form,
            pool,
            cbase,
            closure_class,
            closure_sealed_to,
            deps_json,
            closure_added_at,
            closure_rowid,
        ) in closures
        {
            let deps: Vec<String> = deps_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();

            // Enforce `fact.added_at > closure.added_at` (with rowid tie-break for same-ms appends)
            // so pre-existing facts never falsely reopen a later closure.
            let touching_fact = facts
                .iter()
                .find(|(_, ev, _, _, _, fact_added_at, fact_rowid)| {
                    let is_newer = (fact_added_at.as_str() > closure_added_at.as_str())
                        || (fact_added_at.as_str() == closure_added_at.as_str()
                            && *fact_rowid > closure_rowid);
                    is_newer && ev.iter().any(|e| e == &cid || deps.iter().any(|d| d == e))
                });

            let Some((fact_id, _, fact_stmt, fact_class, fact_sealed_to, _, _)) = touching_fact
            else {
                continue;
            };

            // Strictest-source inheritance (`08-privacy-and-release.md` §1 rule 1);
            // skip if closure and touching fact are sealed to two different families.
            let Some((out_class, out_sealed_to)) = combine_strictest_class(
                &closure_class,
                closure_sealed_to.as_deref(),
                fact_class,
                fact_sealed_to.as_deref(),
            ) else {
                continue;
            };

            let qid = ledger.next_id("q")?;
            let one_line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
            let statement = format!(
                "Reopen closure {cid} ({}) after fact {fact_id}: {}",
                one_line(form.as_deref().unwrap_or("closed form")),
                one_line(fact_stmt)
            );
            let mut q_ev = json!({
                "id": qid,
                "kind": "build",
                "statement": statement,
                "class": out_class,
                "origin": "reopen",
                "card_allowance": 3,
                "state": "open",
                "sources": [cid, fact_id],
            });
            if let Some(st) = out_sealed_to {
                q_ev["sealed_to"] = json!(st);
            }
            if let Some(p) = pool {
                q_ev["pool"] = json!(p);
            }
            if let Some(b) = latest_base.clone().or(cbase) {
                q_ev["base"] = json!(b);
            }
            let parent = question_of_record(ledger, &cid)?;
            if let Some(goal) = goal_for_new_question(ledger, parent.as_deref())? {
                q_ev["goal"] = json!(goal);
            }
            ledger.append("question.created", "runner", q_ev)?;
            ledger.append(
                "claim.changed",
                "runner",
                json!({
                    "id": cid,
                    "reopened_by": fact_id,
                }),
            )?;
            filed.push(qid);
        }

        Ok(filed)
    }

    /// Run one full scheduling pass over the ledger, applying:
    /// - Owner `pinned` questions first
    /// - Rules 1..6 in exact order (`05-work-lifecycle.md` §3.1)
    /// - D16 stagnation guard (3 legs -> change family -> change design -> move on / block pinned)
    /// - D17 reserved largest-pool lane (when `fleet_size >= 2`, target = full ceiling, D16 at 4 legs)
    /// - D19 shared-fact probe guard (3 open questions on one fact -> file & run probe before 4th)
    /// - Stale-price refusal for any `build` citing a stale price (M2-T06c)
    pub fn schedule_pass(
        &self,
        ledger: &mut Ledger,
        input: &SchedulePassInput,
    ) -> Result<SchedulePassOutput> {
        let mut out = SchedulePassOutput::default();
        if input.free_slots == 0 {
            return Ok(out);
        }

        // First detect any newly reopened closures from facts and any Rule 4 combine triggers.
        out.reopen_questions_filed = self.detect_and_file_reopenings(ledger)?;
        out.combine_questions_filed =
            self.detect_and_file_combines(ledger, &input.conflicting_piece_pairs)?;

        let mut providers = input.providers.clone();
        let mut slots_left = input.free_slots;
        let mut card_lanes_used = input.active_card_lanes;
        let mut d17_occupied = input.d17_lane_occupied;
        // A question that its goal does not let start takes no slot and is no barrier.
        let refused: BTreeSet<String> = if self.config.require_charter {
            questions_refused_by_goal(ledger)?.into_keys().collect()
        } else {
            BTreeSet::new()
        };
        let mut d16_skipped = refused.clone();
        let mut stale_checked: BTreeSet<String> = BTreeSet::new();
        // Track assignments made during THIS pass per question (families assigned so far).
        let mut assigned_this_pass: BTreeMap<String, Vec<String>> = BTreeMap::new();

        // Check if Rule 2 new-base barrier is active (open `base_account:*` question with 0 legs).
        let base_account_qid =
            find_pending_base_account_question(ledger)?.filter(|q| !refused.contains(q));

        // Refuse open build questions citing a stale price, deduplicating `start.refused`
        // ledger events since the latest `base.changed` so repeated ticks do not spam the log.
        let already_logged_stale = already_logged_stale_price_questions(ledger)?;
        let stale_builds = find_stale_price_build_questions(ledger)?;
        for (qid, pid) in stale_builds {
            if stale_checked.insert(qid.clone()) {
                out.stale_price_refusals.push(StalePriceRefusal {
                    question_id: qid.clone(),
                    price_claim_id: pid.clone(),
                });
                if !already_logged_stale.contains(&qid) {
                    let first_provider = providers
                        .first()
                        .map(|p| p.provider.as_str())
                        .unwrap_or("claude");
                    ledger.append(
                        "start.refused",
                        "runner",
                        json!({
                            "provider": first_provider,
                            "reason": "stale_price",
                            "question": qid,
                            "detail": format!("price {pid} is stale after base change"),
                        }),
                    )?;
                }
            }
        }

        while slots_left > 0 {
            // Check if any provider still has a free session.
            if !providers.iter().any(|p| p.free_sessions() > 0) {
                break;
            }

            // Determine if this slot should serve the D17 largest-pool / D62 unsteered lane:
            // Reserved when fleet_size >= 2, no leg occupies D17 yet, no Rule 2 base-account barrier,
            // and no pinned question needs immediate priority.
            let has_pinned =
                !find_pinned_questions(ledger, &d16_skipped, &assigned_this_pass)?.is_empty();
            let d17_candidate = if input.fleet_size >= 2
                && !d17_occupied
                && base_account_qid.is_none()
                && !has_pinned
            {
                find_largest_non_stale_priced_question(ledger, &d16_skipped)?
            } else {
                None
            };

            // If we are down to the last reserved slot for D17 (or D17 is vacant and no higher Rule 1 lift exists),
            // let D17 claim the slot!
            let has_open_lift =
                !find_rule1_lifts(ledger, &refused, &assigned_this_pass)?.is_empty();
            let use_d17_now = d17_candidate.is_some() && (slots_left == 1 || !has_open_lift);

            if use_d17_now {
                if let Some((qid, ceiling_opt)) = d17_candidate {
                    if let Some(assign) = self.try_assign_question(
                        ledger,
                        &qid,
                        ScheduleRule::Rule5Priced,
                        true,
                        ceiling_opt,
                        None,
                        &mut providers,
                        &mut card_lanes_used,
                        &mut assigned_this_pass,
                        &mut d16_skipped,
                        &mut out,
                    )? {
                        // Only mark `d17_occupied = true` when the assignment actually occupies
                        // the D17 lane (NOT when D19 intercepted it with an `account` probe!).
                        if assign.is_d17_largest_pool {
                            d17_occupied = true;
                        }
                        out.assignments.push(assign);
                        slots_left -= 1;
                        continue;
                    }
                }
            }

            // 0. Owner `pinned` questions go before every rule (`05 §3.1`, `§3.2`).
            if let Some(qid) = find_pinned_questions(ledger, &d16_skipped, &assigned_this_pass)?
                .into_iter()
                .next()
            {
                if let Some(assign) = self.try_assign_question(
                    ledger,
                    &qid,
                    ScheduleRule::Pinned,
                    false,
                    None,
                    None,
                    &mut providers,
                    &mut card_lanes_used,
                    &mut assigned_this_pass,
                    &mut d16_skipped,
                    &mut out,
                )? {
                    out.assignments.push(assign);
                    slots_left -= 1;
                    continue;
                }
            }

            // Rule 1: New public piece with stated mechanism -> `lift` (within 30m, queue priority 3).
            if let Some(qid) = find_rule1_lifts(ledger, &refused, &assigned_this_pass)?
                .into_iter()
                .next()
            {
                if let Some(assign) = self.try_assign_question(
                    ledger,
                    &qid,
                    ScheduleRule::Rule1Lift,
                    false,
                    None,
                    None,
                    &mut providers,
                    &mut card_lanes_used,
                    &mut assigned_this_pass,
                    &mut d16_skipped,
                    &mut out,
                )? {
                    out.assignments.push(assign);
                    slots_left -= 1;
                    continue;
                }
            }

            // Rule 2: New base -> one `account` leg on stored trials BEFORE any `build` leg.
            // Break out of the pass immediately after scheduling (or waiting for) the new-base
            // `account` leg so no `build` leg can start in the same pass (M2-T06b)!
            if let Some(ref acct_qid) = base_account_qid {
                if !assigned_this_pass.contains_key(acct_qid) {
                    if let Some(assign) = self.try_assign_question(
                        ledger,
                        acct_qid,
                        ScheduleRule::Rule2NewBase,
                        false,
                        None,
                        None,
                        &mut providers,
                        &mut card_lanes_used,
                        &mut assigned_this_pass,
                        &mut d16_skipped,
                        &mut out,
                    )? {
                        out.assignments.push(assign);
                    }
                }
                break;
            }

            // Rule 3: Reopened closure -> `build` leg with closure attached, starting with one probe.
            let mut matched = false;
            for qid in find_rule3_reopens(ledger, &d16_skipped, &assigned_this_pass)? {
                if let Some(assign) = self.try_assign_question(
                    ledger,
                    &qid,
                    ScheduleRule::Rule3Reopen,
                    false,
                    None,
                    None,
                    &mut providers,
                    &mut card_lanes_used,
                    &mut assigned_this_pass,
                    &mut d16_skipped,
                    &mut out,
                )? {
                    out.assignments.push(assign);
                    slots_left -= 1;
                    matched = true;
                    break;
                }
            }
            if matched {
                continue;
            }

            // Rule 4: Two kept pieces not yet stacked (if conflicting) or two unembargoed cards on one pool -> `combine`.
            for qid in find_rule4_combines(ledger, &d16_skipped, &assigned_this_pass)? {
                if let Some(assign) = self.try_assign_question(
                    ledger,
                    &qid,
                    ScheduleRule::Rule4Combine,
                    false,
                    None,
                    None,
                    &mut providers,
                    &mut card_lanes_used,
                    &mut assigned_this_pass,
                    &mut d16_skipped,
                    &mut out,
                )? {
                    out.assignments.push(assign);
                    slots_left -= 1;
                    matched = true;
                    break;
                }
            }
            if matched {
                continue;
            }

            // Rule 5: Priced question ranked by `measured_ceiling * capture_ratio / expected_card_minutes`.
            let ranked_priced = self.rank_priced_questions(ledger)?;
            for rq in &ranked_priced {
                if d16_skipped.contains(&rq.question_id) {
                    continue;
                }
                let max_builders = if rq.measured_ceiling >= self.config.all_hands_ceiling_units {
                    usize::MAX // Every free cleared leg!
                } else {
                    2 // Blind pair from different families (D26).
                };
                let existing_active = count_active_or_waiting_legs(ledger, &rq.question_id)?
                    + assigned_this_pass.get(&rq.question_id).map_or(0, Vec::len);
                if existing_active >= max_builders {
                    continue;
                }

                if let Some(assign) = self.try_assign_question(
                    ledger,
                    &rq.question_id,
                    ScheduleRule::Rule5Priced,
                    false,
                    None,
                    Some(rq.rank),
                    &mut providers,
                    &mut card_lanes_used,
                    &mut assigned_this_pass,
                    &mut d16_skipped,
                    &mut out,
                )? {
                    out.assignments.push(assign);
                    slots_left -= 1;
                    matched = true;
                    break;
                }
            }
            if matched {
                continue;
            }

            // Rule 6: Fewer than 3 priced questions open -> `account` leg on least recently examined subsystem.
            let open_priced_count = count_open_non_stale_priced_questions(ledger, &refused)?;
            if open_priced_count < 3 {
                // First pick an already-open account question (including any D19 probe!), or file one for
                // the least recently examined subsystem.
                let acct_qid =
                    match find_open_account_question(ledger, &refused, &assigned_this_pass)? {
                        Some(existing) => Some(existing),
                        // One that could not start would be filed anew at every pass.
                        None if self.config.require_charter
                            && refusal_of_goal(
                                ledger,
                                goal_for_new_question(ledger, None)?.as_deref(),
                                "account",
                            )?
                            .is_some() =>
                        {
                            None
                        }
                        None => {
                            if let Some(subsys) = pick_least_recently_examined_subsystem(
                                ledger,
                                &self.config.subsystems,
                            )? {
                                let new_qid = file_subsystem_account_question(ledger, &subsys)?;
                                out.account_questions_filed.push(new_qid.clone());
                                Some(new_qid)
                            } else {
                                None
                            }
                        }
                    };
                if let Some(qid) = acct_qid {
                    if let Some(assign) = self.try_assign_question(
                        ledger,
                        &qid,
                        ScheduleRule::Rule6Account,
                        false,
                        None,
                        None,
                        &mut providers,
                        &mut card_lanes_used,
                        &mut assigned_this_pass,
                        &mut d16_skipped,
                        &mut out,
                    )? {
                        out.assignments.push(assign);
                        slots_left -= 1;
                        continue;
                    }
                }
            }

            // Fallback (05 §3.1 OPEN/PROPOSED): when Rule 5 has no priced work, one builder (not two)
            // on an unpriced `build` question (never one with a stale price).
            for qid in find_unpriced_build_questions(ledger, &d16_skipped, &assigned_this_pass)? {
                if let Some(assign) = self.try_assign_question(
                    ledger,
                    &qid,
                    ScheduleRule::Rule5Priced,
                    false,
                    None,
                    None,
                    &mut providers,
                    &mut card_lanes_used,
                    &mut assigned_this_pass,
                    &mut d16_skipped,
                    &mut out,
                )? {
                    out.assignments.push(assign);
                    slots_left -= 1;
                    matched = true;
                    break;
                }
            }
            if matched {
                continue;
            }

            // Nothing more can be scheduled on this pass.
            break;
        }

        Ok(out)
    }

    /// Record a scheduled assignment as `leg.started` (with its `rule` number or `"pin"`)
    /// and transition the question to `active` (`02-data-model.md` §5.4, M2-13).
    ///
    /// Also enforces stale-price refusal at dispatch time (M2-T06c).
    #[allow(clippy::too_many_arguments)]
    pub fn record_leg_start(
        &self,
        ledger: &mut Ledger,
        assignment: &ScheduledAssignment,
        model: &str,
        tool_version: &str,
        base_id: &str,
        base_commit: &str,
        brief_hash: &str,
    ) -> Result<String> {
        if assignment.kind == "build" {
            if let Err(stale_pid) =
                verify_question_price_not_stale(ledger, &assignment.question_id)?
            {
                ledger.append(
                    "start.refused",
                    "runner",
                    json!({
                        "provider": assignment.provider.as_str(),
                        "reason": "stale_price",
                        "question": assignment.question_id,
                        "detail": format!("cannot start build citing stale price {stale_pid}"),
                    }),
                )?;
                return Err(BenchError::Refused(format!(
                    "stale_price: question {} cites stale price {stale_pid}",
                    assignment.question_id
                )));
            }
        }

        let leg_id = ledger.next_id("l")?;
        ledger.append(
            "leg.started",
            "runner",
            json!({
                "id": leg_id,
                "question": assignment.question_id,
                "family": assignment.family,
                "provider": assignment.provider.as_str(),
                "model": model,
                "tool_version": tool_version,
                "base": base_id,
                "commit": base_commit,
                "brief": brief_hash,
                "quota_before": [],
                "ceiling_minutes": assignment.ceiling_minutes,
                "rule": assignment.rule.as_ledger_value(),
            }),
        )?;
        ledger.append(
            "question.changed",
            "runner",
            json!({
                "id": assignment.question_id,
                "state": "active",
            }),
        )?;
        Ok(leg_id)
    }

    /// Attempt to assign one free provider slot to `question_id`, enforcing:
    /// - Stale price refusal (for `build`)
    /// - D19 shared-fact probe guard (before starting a 4th open question resting on one fact)
    /// - D16 stagnation guard (3 legs, or 4 on D17 -> change family -> change design -> move/block)
    /// - Privacy clearance & blind-pair / 3rd-family combine rules
    /// - D27 card-requesting lane budget (max 2, given to `build`/`combine` first)
    #[allow(clippy::too_many_arguments)]
    fn try_assign_question(
        &self,
        ledger: &mut Ledger,
        question_id: &str,
        rule: ScheduleRule,
        is_d17: bool,
        target_override: Option<f64>,
        rank_score: Option<f64>,
        providers: &mut [ProviderSlot],
        card_lanes_used: &mut usize,
        assigned_this_pass: &mut BTreeMap<String, Vec<String>>,
        d16_skipped: &mut BTreeSet<String>,
        out: &mut SchedulePassOutput,
    ) -> Result<Option<ScheduledAssignment>> {
        let q = load_question_row(ledger, question_id)?;
        if q.state == "closed" || q.state == "blocked" {
            return Ok(None);
        }

        // Stale-price refusal check for build questions (M2-T06c).
        if q.kind == "build" {
            if let Err(stale_pid) = verify_question_price_not_stale(ledger, question_id)? {
                out.stale_price_refusals.push(StalePriceRefusal {
                    question_id: question_id.to_string(),
                    price_claim_id: stale_pid,
                });
                d16_skipped.insert(question_id.to_string());
                return Ok(None);
            }
        }

        // D19: If this question would start its FIRST leg and rests on a fact shared by 3 other
        // non-closed questions, file (or wait for) an independent `account` probe first!
        if q.kind != "account" {
            let total_legs = count_all_legs(ledger, question_id)?;
            if total_legs == 0 {
                if let Some(probe_qid) =
                    check_or_file_d19_probe(ledger, &q, self.config.require_charter)?
                {
                    if !out.d19_probes_filed.contains(&probe_qid) {
                        out.d19_probes_filed.push(probe_qid.clone());
                    }
                    // Try to immediately schedule the probe instead of the 4th question!
                    let probe_q = load_question_row(ledger, &probe_qid)?;
                    if probe_q.state == "open" && !assigned_this_pass.contains_key(&probe_qid) {
                        if let Some(probe_assign) = self.allocate_provider_for_question(
                            ledger,
                            &probe_q,
                            ScheduleRule::Rule6Account,
                            false,
                            None,
                            None,
                            D16Action::None,
                            Vec::new(),
                            &BTreeSet::new(),
                            providers,
                            card_lanes_used,
                            assigned_this_pass,
                            "D19 independent probe before 4th question on shared fact",
                        )? {
                            return Ok(Some(probe_assign));
                        }
                    }
                    // The 4th question MUST wait until the probe closes!
                    d16_skipped.insert(question_id.to_string());
                    return Ok(None);
                }
            }
        }

        // D16: Check stagnation after 3 legs (or 4 on D17 largest-pool lane) without kept gain.
        let d16_limit = if is_d17 {
            D17_D16_LIMIT
        } else {
            DEFAULT_D16_LIMIT
        };
        let (d16_action, preferred_family, forbidden_forms) =
            evaluate_d16(ledger, &q, d16_limit, providers)?;

        match &d16_action {
            D16Action::BlockPinned => {
                ledger.append(
                    "question.changed",
                    "runner",
                    json!({
                        "id": q.id,
                        "state": "blocked",
                        "reason": "D16 exhausted on pinned question",
                    }),
                )?;
                ledger.append(
                    "alert.sent",
                    "runner",
                    json!({
                        "code": "d16_pinned_blocked",
                        "text": format!("Pinned question {} blocked after D16 with nothing left to change", q.id),
                        "delivered": true,
                        "record": q.id,
                    }),
                )?;
                out.d16_blocked_questions.push(q.id.clone());
                d16_skipped.insert(q.id.clone());
                return Ok(None);
            }
            D16Action::MoveToNextQuestion => {
                d16_skipped.insert(q.id.clone());
                return Ok(None);
            }
            D16Action::ChangeDesign { .. } | D16Action::None | D16Action::ChangeFamily { .. } => {}
        }

        // Families already active/waiting on this question (blind pairs require DIFFERENT families, D26),
        // plus for `combine` avoid families that authored either piece/card where class allows!
        let mut avoid_families = active_families_on_question(ledger, &q.id)?;
        if let Some(pass_fams) = assigned_this_pass.get(&q.id) {
            for f in pass_fams {
                avoid_families.insert(f.clone());
            }
        }

        let mut soft_avoid_families = BTreeSet::new();
        if q.kind == "combine" {
            soft_avoid_families = author_families_for_combine(ledger, &q)?;
        }

        // For `D16Action::ChangeFamily`, prefer the chosen untried family specifically.
        let reason = if is_d17 {
            format!(
                "D17 largest non-stale pool (target {:.2}, D16 limit 4)",
                target_override.unwrap_or(0.0)
            )
        } else {
            format!("rule {:?}", rule)
        };

        // First try strict avoidance (different family for blind pair / 3rd family for combine / D16 change family).
        let mut combined_avoid = avoid_families.clone();
        combined_avoid.extend(soft_avoid_families.iter().cloned());

        if let Some(ref forced_fam) = preferred_family {
            if let Some(idx) = find_provider_index(
                providers,
                q.class,
                q.sealed_to.as_deref(),
                &avoid_families,
                Some(forced_fam.as_str()),
                q.kind == "lift",
            ) {
                return self
                    .commit_provider_slot(
                        idx,
                        &q,
                        rule,
                        is_d17,
                        target_override,
                        rank_score,
                        d16_action,
                        forbidden_forms,
                        providers,
                        card_lanes_used,
                        assigned_this_pass,
                        &reason,
                    )
                    .map(Some);
            }
            // D16 requires changing to an untried family that is currently busy: wait for it
            // instead of falling back to an already-tried family!
            if matches!(d16_action, D16Action::ChangeFamily { .. }) {
                d16_skipped.insert(q.id.clone());
                return Ok(None);
            }
        }

        if let Some(idx) = find_provider_index(
            providers,
            q.class,
            q.sealed_to.as_deref(),
            &combined_avoid,
            None,
            q.kind == "lift",
        ) {
            return self
                .commit_provider_slot(
                    idx,
                    &q,
                    rule,
                    is_d17,
                    target_override,
                    rank_score,
                    d16_action,
                    forbidden_forms,
                    providers,
                    card_lanes_used,
                    assigned_this_pass,
                    &reason,
                )
                .map(Some);
        }

        // For `combine` when class only allows 2 families (e.g. `private` with Claude & GPT),
        // relax `soft_avoid_families` so the combine still runs rather than starving.
        if q.kind == "combine" && !soft_avoid_families.is_empty() {
            if let Some(idx) = find_provider_index(
                providers,
                q.class,
                q.sealed_to.as_deref(),
                &avoid_families,
                None,
                false,
            ) {
                return self
                    .commit_provider_slot(
                        idx,
                        &q,
                        rule,
                        is_d17,
                        target_override,
                        rank_score,
                        d16_action,
                        forbidden_forms,
                        providers,
                        card_lanes_used,
                        assigned_this_pass,
                        "rule 4 combine (no 3rd cleared family available)",
                    )
                    .map(Some);
            }
        }

        // For all-hands ceiling >= 3.0 units, allow second leg of an already-working family once
        // all distinct cleared families are already engaged!
        if q.kind == "build"
            && is_all_hands_question(ledger, &q, self.config.all_hands_ceiling_units)?
        {
            if let Some(idx) = find_provider_index(
                providers,
                q.class,
                q.sealed_to.as_deref(),
                &BTreeSet::new(),
                None,
                false,
            ) {
                return self
                    .commit_provider_slot(
                        idx,
                        &q,
                        rule,
                        is_d17,
                        target_override,
                        rank_score,
                        d16_action,
                        forbidden_forms,
                        providers,
                        card_lanes_used,
                        assigned_this_pass,
                        "rule 5 all-hands (measured ceiling >= 3.0 units)",
                    )
                    .map(Some);
            }
        }

        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn allocate_provider_for_question(
        &self,
        _ledger: &Ledger,
        q: &QuestionRow,
        rule: ScheduleRule,
        is_d17: bool,
        target_override: Option<f64>,
        rank_score: Option<f64>,
        d16_action: D16Action,
        forbidden_forms: Vec<String>,
        avoid_families: &BTreeSet<String>,
        providers: &mut [ProviderSlot],
        card_lanes_used: &mut usize,
        assigned_this_pass: &mut BTreeMap<String, Vec<String>>,
        reason: &str,
    ) -> Result<Option<ScheduledAssignment>> {
        let Some(idx) = find_provider_index(
            providers,
            q.class,
            q.sealed_to.as_deref(),
            avoid_families,
            None,
            q.kind == "lift",
        ) else {
            return Ok(None);
        };
        self.commit_provider_slot(
            idx,
            q,
            rule,
            is_d17,
            target_override,
            rank_score,
            d16_action,
            forbidden_forms,
            providers,
            card_lanes_used,
            assigned_this_pass,
            reason,
        )
        .map(Some)
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_provider_slot(
        &self,
        idx: usize,
        q: &QuestionRow,
        rule: ScheduleRule,
        is_d17: bool,
        target_override: Option<f64>,
        rank_score: Option<f64>,
        d16_action: D16Action,
        forbidden_forms: Vec<String>,
        providers: &mut [ProviderSlot],
        card_lanes_used: &mut usize,
        assigned_this_pass: &mut BTreeMap<String, Vec<String>>,
        reason: &str,
    ) -> Result<ScheduledAssignment> {
        let slot = &mut providers[idx];
        slot.active_sessions += 1;
        let provider = slot.provider;
        let family = slot.family.clone();

        // Card-requesting rights (D27): max 2 lanes, given to `build` & `combine` first (`05 §3.3`),
        // never given to `open`-only lift legs (program measures lifts after porting).
        let wants_card = matches!(q.kind.as_str(), "build" | "combine" | "account")
            && slot.clearance >= Clearance::Private;
        let can_request_card =
            if wants_card && *card_lanes_used < self.config.max_card_requesting_lanes {
                *card_lanes_used += 1;
                true
            } else {
                false
            };

        let card_priority = match q.kind.as_str() {
            "lift" => 3,
            "combine" => 2,
            "account" => 4,
            _ => 5,
        };
        let ceiling_minutes = if q.kind == "lift" { 20 } else { 90 };

        assigned_this_pass
            .entry(q.id.clone())
            .or_default()
            .push(family.clone());

        Ok(ScheduledAssignment {
            question_id: q.id.clone(),
            kind: q.kind.clone(),
            rule,
            provider,
            family,
            class: q.class,
            can_request_card,
            card_priority,
            ceiling_minutes,
            is_d17_largest_pool: is_d17,
            target_override,
            d16_action,
            forbidden_forms,
            rank_score,
            reason: reason.to_string(),
        })
    }

    /// Detect Rule 4 combine opportunities:
    /// (a) conflicting kept pieces passed in `conflicting_pairs`, or
    /// (b) two unembargoed `card` claims touching the same `pool` (`05 §7.1`).
    fn detect_and_file_combines(
        &self,
        ledger: &mut Ledger,
        conflicting_pairs: &[ConflictingPiecePair],
    ) -> Result<Vec<String>> {
        let mut filed = Vec::new();
        let current_base = ledger.latest_base()?.map(|b| b.0);

        // (a) Conflicting kept pieces not yet stacked.
        for pair in conflicting_pairs {
            if pair.class == PrivacyClass::Sealed && pair.sealed_to.is_none() {
                continue;
            }
            let (a, b) = if pair.piece_a <= pair.piece_b {
                (&pair.piece_a, &pair.piece_b)
            } else {
                (&pair.piece_b, &pair.piece_a)
            };
            let pool = format!("combine:{a}+{b}");
            if has_existing_combine(ledger, &pool, current_base.as_deref())? {
                continue;
            }
            // A pair of two goals would have no goal to be measured for.
            let goal = goal_of_source(ledger, a)?;
            if goal != goal_of_source(ledger, b)? {
                continue;
            }
            let qid = ledger.next_id("q")?;
            let mut ev = json!({
                "id": qid,
                "kind": "combine",
                "statement": format!("Combine kept pieces {a} and {b} into one switchable tree and measure the pair"),
                "pool": pool,
                "class": pair.class.as_str(),
                "origin": "scheduler",
                "card_allowance": 3,
                "state": "open",
                "sources": [a, b],
            });
            if let Some(ref st) = pair.sealed_to {
                if pair.class == PrivacyClass::Sealed {
                    ev["sealed_to"] = json!(st);
                }
            }
            if let Some(ref base_id) = current_base {
                ev["base"] = json!(base_id);
            }
            if let Some(goal) = goal {
                ev["goal"] = json!(goal);
            }
            ledger.append("question.created", "runner", ev)?;
            filed.push(qid);
        }

        // (b) Two unembargoed `card` claims on the current base touching one `pool` (`05 §3.1 rule 4 & §7.1`).
        type CardInfo = (String, String, String, Option<String>, Option<String>);
        let cards: Vec<CardInfo> = {
            let mut stmt = ledger
                .connection()
                .prepare(
                    "SELECT id, pool, class, sealed_to, leg \
                     FROM claim \
                     WHERE kind = 'card' AND embargo IS NULL AND withdrawn = 0 \
                       AND pool IS NOT NULL AND trim(pool) <> '' \
                       AND (?1 IS NULL OR base IS NULL OR base = ?1) \
                     ORDER BY added_at ASC, id ASC",
                )
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let rows = stmt
                .query_map([current_base.as_deref()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            rows
        };

        let mut by_pool: BTreeMap<String, Vec<CardInfo>> = BTreeMap::new();
        for card in cards {
            by_pool.entry(card.1.clone()).or_default().push(card);
        }

        for (pool_name, group) in by_pool {
            if group.len() < 2 {
                continue;
            }
            let combine_pool = format!("combine_cards:{pool_name}");
            if has_existing_combine(ledger, &combine_pool, current_base.as_deref())? {
                continue;
            }
            // Find the first compatible pair (one goal, and respecting `sealed_to` non-conflict).
            let mut goals = Vec::with_capacity(group.len());
            for card in &group {
                goals.push(goal_of_source(ledger, &card.0)?);
            }
            type Pair<'a> = (&'a CardInfo, &'a CardInfo, &'static str, Option<String>);
            let mut chosen: Option<(Pair, Option<String>)> = None;
            'outer: for i in 0..group.len() {
                for j in (i + 1)..group.len() {
                    if goals[i] != goals[j] {
                        continue;
                    }
                    if let Some((out_class, out_sealed_to)) = combine_strictest_class(
                        &group[i].2,
                        group[i].3.as_deref(),
                        &group[j].2,
                        group[j].3.as_deref(),
                    ) {
                        chosen = Some((
                            (&group[i], &group[j], out_class, out_sealed_to),
                            goals[i].clone(),
                        ));
                        break 'outer;
                    }
                }
            }
            let Some(((c1, c2, out_class, out_sealed_to), goal)) = chosen else {
                continue;
            };
            let qid = ledger.next_id("q")?;
            let mut ev = json!({
                "id": qid,
                "kind": "combine",
                "statement": format!("Combine cards {} and {} on pool {pool_name} and measure the pair", c1.0, c2.0),
                "pool": combine_pool,
                "class": out_class,
                "origin": "scheduler",
                "card_allowance": 3,
                "state": "open",
                "sources": [c1.0, c2.0],
            });
            if let Some(st) = out_sealed_to {
                ev["sealed_to"] = json!(st);
            }
            if let Some(ref base_id) = current_base {
                ev["base"] = json!(base_id);
            }
            if let Some(goal) = goal {
                ev["goal"] = json!(goal);
            }
            ledger.append("question.created", "runner", ev)?;
            filed.push(qid);
        }

        Ok(filed)
    }
}

// ---------------------------------------------------------------------------
// Internal Ledger Query & Guard Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct QuestionRow {
    id: String,
    kind: String,
    pool: Option<String>,
    price: Option<String>,
    class: PrivacyClass,
    sealed_to: Option<String>,
    state: String,
    base: Option<String>,
    sources: Vec<String>,
    pinned: bool,
}

/// The questions that `check_goal_start_gate` refuses, each with its reason and detail.
pub(crate) fn questions_refused_by_goal(ledger: &Ledger) -> Result<BTreeMap<String, String>> {
    let questions: Vec<(String, String)> = {
        let mut stmt = ledger
            .connection()
            .prepare("SELECT id, kind FROM question WHERE state IN ('open', 'active', 'waiting')")
            .map_err(|e| BenchError::Core(HxCoreError::Sql(e)))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| BenchError::Core(HxCoreError::Sql(e)))?;
        rows.collect::<std::result::Result<_, _>>()
            .map_err(|e| BenchError::Core(HxCoreError::Sql(e)))?
    };
    let mut refused = BTreeMap::new();
    for (id, kind) in questions {
        if let Some(why) = refusal_of_question(ledger, &id, &kind)? {
            refused.insert(id, why);
        }
    }
    Ok(refused)
}

fn refusal_of_question(ledger: &Ledger, question: &str, kind: &str) -> Result<Option<String>> {
    match goal_for_work(ledger, Some(question))? {
        WorkGoal::One(goal) => refusal_of_goal(ledger, Some(&goal), kind),
        WorkGoal::None | WorkGoal::Several(_) => Ok(Some(format!(
            "no_charter: question '{question}' belongs to no goal; no leg starts for it"
        ))),
    }
}

fn refusal_of_goal(ledger: &Ledger, goal: Option<&str>, kind: &str) -> Result<Option<String>> {
    match check_goal_start_gate(ledger, goal, kind, false) {
        Ok(()) => Ok(None),
        Err(HxCoreError::Epistemic(why)) => Ok(Some(why)),
        Err(e) => Err(BenchError::Core(e)),
    }
}

/// The goal that a combine question takes from one of its two sources.
fn goal_of_source(ledger: &Ledger, record_id: &str) -> Result<Option<String>> {
    let parent = question_of_record(ledger, record_id)?;
    Ok(goal_for_new_question(ledger, parent.as_deref())?)
}

fn load_question_row(ledger: &Ledger, question_id: &str) -> Result<QuestionRow> {
    ledger
        .connection()
        .query_row(
            "SELECT id, kind, pool, price, class, sealed_to, state, base, sources, pinned \
             FROM question WHERE id = ?1",
            [question_id],
            |r| {
                let class_str: String = r.get(4)?;
                let sources_str: String = r.get(8)?;
                let pinned_int: i64 = r.get(9)?;
                Ok(QuestionRow {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    pool: r.get(2)?,
                    price: r.get(3)?,
                    class: parse_privacy_class(&class_str),
                    sealed_to: r.get(5)?,
                    state: r.get(6)?,
                    base: r.get(7)?,
                    sources: serde_json::from_str(&sources_str).unwrap_or_default(),
                    pinned: pinned_int != 0,
                })
            },
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))
}

fn parse_privacy_class(s: &str) -> PrivacyClass {
    match s {
        "open" => PrivacyClass::Open,
        "sealed" => PrivacyClass::Sealed,
        _ => PrivacyClass::Private,
    }
}

/// Compute the strictest `(class, sealed_to)` from two sources (`08-privacy-and-release.md` §1 rule 1).
/// Returns `None` if the two sources are sealed to two incompatible families (or `sealed` lacks `sealed_to`).
fn combine_strictest_class(
    class_a: &str,
    sealed_a: Option<&str>,
    class_b: &str,
    sealed_b: Option<&str>,
) -> Option<(&'static str, Option<String>)> {
    match (class_a == "sealed", class_b == "sealed") {
        (true, true) => {
            let a = sealed_a.map(str::trim).filter(|s| !s.is_empty())?;
            let b = sealed_b.map(str::trim).filter(|s| !s.is_empty())?;
            if a.eq_ignore_ascii_case(b) {
                Some(("sealed", Some(a.to_string())))
            } else {
                None
            }
        }
        (true, false) => {
            let a = sealed_a.map(str::trim).filter(|s| !s.is_empty())?;
            Some(("sealed", Some(a.to_string())))
        }
        (false, true) => {
            let b = sealed_b.map(str::trim).filter(|s| !s.is_empty())?;
            Some(("sealed", Some(b.to_string())))
        }
        (false, false) => {
            if class_a == "private" || class_b == "private" {
                Some(("private", None))
            } else {
                Some(("open", None))
            }
        }
    }
}

fn has_existing_combine(ledger: &Ledger, pool: &str, current_base: Option<&str>) -> Result<bool> {
    let exists: i64 = ledger
        .connection()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM question \
             WHERE kind = 'combine' AND pool = ?1 \
               AND (?2 IS NULL OR base IS NULL OR base = ?2))",
            params![pool, current_base],
            |r| r.get(0),
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(exists != 0)
}

fn already_logged_stale_price_questions(ledger: &Ledger) -> Result<BTreeSet<String>> {
    let mut logged = BTreeSet::new();
    for ev in ledger.all_events()?.into_iter().rev() {
        if ev.event_type == "base.changed" {
            break;
        }
        if ev.event_type == "start.refused"
            && ev.data.get("reason").and_then(Value::as_str) == Some("stale_price")
        {
            if let Some(q) = ev.data.get("question").and_then(Value::as_str) {
                logged.insert(q.to_string());
            }
        }
    }
    Ok(logged)
}

fn find_stale_price_build_questions(ledger: &Ledger) -> Result<Vec<(String, String)>> {
    let mut stmt = ledger
        .connection()
        .prepare(&format!(
            "SELECT q.id, c.id \
             FROM question q JOIN claim c ON q.price = c.id \
             WHERE q.kind = 'build' AND q.state IN ('open', 'active', 'waiting') \
               AND {PRICE_IS_STALE} \
             ORDER BY q.id ASC",
        ))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(rows)
}

fn find_pinned_questions(
    ledger: &Ledger,
    skipped: &BTreeSet<String>,
    assigned: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<String>> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT id FROM question \
             WHERE pinned = 1 AND state IN ('open', 'active', 'waiting') \
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    let mut out = Vec::new();
    for id in ids {
        if skipped.contains(&id) {
            continue;
        }
        let active =
            count_active_or_waiting_legs(ledger, &id)? + assigned.get(&id).map_or(0, Vec::len);
        if active == 0 {
            out.push(id);
        }
    }
    Ok(out)
}

fn find_rule1_lifts(
    ledger: &Ledger,
    refused: &BTreeSet<String>,
    assigned: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<String>> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT id FROM question \
             WHERE kind = 'lift' AND state = 'open' \
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(ids
        .into_iter()
        .filter(|id| !refused.contains(id) && !assigned.contains_key(id))
        .collect())
}

fn find_pending_base_account_question(ledger: &Ledger) -> Result<Option<String>> {
    let Some((latest_base_id, _, _, _)) = ledger.latest_base()? else {
        return Ok(None);
    };
    let pool = format!("base_account:{latest_base_id}");
    // Pending if an open `account` question exists for this base with 0 legs started so far.
    let qid: Option<String> = ledger
        .connection()
        .query_row(
            "SELECT q.id FROM question q \
             WHERE q.kind = 'account' AND q.pool = ?1 AND q.state = 'open' \
               AND NOT EXISTS (SELECT 1 FROM leg l WHERE l.question = q.id) \
             LIMIT 1",
            [&pool],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(qid)
}

fn find_rule3_reopens(
    ledger: &Ledger,
    skipped: &BTreeSet<String>,
    assigned: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<String>> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT id FROM question \
             WHERE kind = 'build' AND origin = 'reopen' AND state = 'open' \
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(ids
        .into_iter()
        .filter(|id| !skipped.contains(id) && !assigned.contains_key(id))
        .collect())
}

fn find_rule4_combines(
    ledger: &Ledger,
    skipped: &BTreeSet<String>,
    assigned: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<String>> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT id FROM question \
             WHERE kind = 'combine' AND state = 'open' \
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(ids
        .into_iter()
        .filter(|id| !skipped.contains(id) && !assigned.contains_key(id))
        .collect())
}

fn find_largest_non_stale_priced_question(
    ledger: &Ledger,
    skipped: &BTreeSet<String>,
) -> Result<Option<(String, Option<f64>)>> {
    // D17 / D62: Reject strategist-originated questions on the reserved D17 / unsteered lane,
    // and prioritize explicitly `unsteered = 1` questions first.
    let mut stmt = ledger
        .connection()
        .prepare(&format!(
            "SELECT q.id, c.value \
             FROM question q JOIN claim c ON q.price = c.id \
             WHERE q.kind = 'build' AND q.state IN ('open', 'active', 'waiting') \
               AND q.origin <> 'strategist' \
               AND c.kind = 'price' AND c.origin = 'measured' \
               AND NOT {PRICE_IS_STALE} AND c.withdrawn = 0 AND c.value IS NOT NULL \
             ORDER BY q.unsteered DESC, c.value DESC, q.id ASC",
        ))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows: Vec<(String, f64)> = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    if let Some((id, val)) = rows.into_iter().find(|(id, _)| !skipped.contains(id)) {
        return Ok(Some((id, Some(val))));
    }

    // D62 fallback: honor explicitly `unsteered = 1` non-strategist questions even when unpriced
    // (e.g. pairwise/blocks goals).
    let mut ustmt = ledger
        .connection()
        .prepare(
            "SELECT id FROM question \
             WHERE unsteered = 1 AND origin <> 'strategist' \
               AND state IN ('open', 'active', 'waiting') \
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let urows: Vec<String> = ustmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    Ok(urows
        .into_iter()
        .find(|id| !skipped.contains(id))
        .map(|id| (id, None)))
}

fn count_open_non_stale_priced_questions(
    ledger: &Ledger,
    refused: &BTreeSet<String>,
) -> Result<usize> {
    let mut stmt = ledger
        .connection()
        .prepare(&format!(
            "SELECT q.id \
             FROM question q JOIN claim c ON q.price = c.id \
             WHERE q.kind = 'build' AND q.state IN ('open', 'active', 'waiting') \
               AND c.kind = 'price' AND c.origin = 'measured' \
               AND NOT {PRICE_IS_STALE} AND c.withdrawn = 0",
        ))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(ids.iter().filter(|id| !refused.contains(*id)).count())
}

fn find_open_account_question(
    ledger: &Ledger,
    refused: &BTreeSet<String>,
    assigned: &BTreeMap<String, Vec<String>>,
) -> Result<Option<String>> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT id FROM question \
             WHERE kind = 'account' AND state = 'open' \
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(ids
        .into_iter()
        .find(|id| !refused.contains(id) && !assigned.contains_key(id)))
}

fn pick_least_recently_examined_subsystem(
    ledger: &Ledger,
    subsystems: &[String],
) -> Result<Option<String>> {
    if subsystems.is_empty() {
        return Ok(None);
    }
    let mut best: Option<(Option<String>, usize, String)> = None;
    for (idx, subsys) in subsystems.iter().enumerate() {
        let last_seen: Option<String> = ledger
            .connection()
            .query_row(
                "SELECT MAX(changed_at) FROM question \
                 WHERE kind = 'account' AND lower(COALESCE(pool, '')) = lower(?1)",
                [subsys],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            .flatten();

        let is_older = match &best {
            None => true,
            Some((best_ts, best_idx, _)) => match (&last_seen, best_ts) {
                (None, Some(_)) => true,
                (Some(_), None) => false,
                (None, None) => idx < *best_idx,
                (Some(a), Some(b)) => a < b || (a == b && idx < *best_idx),
            },
        };
        if is_older {
            best = Some((last_seen, idx, subsys.clone()));
        }
    }
    Ok(best.map(|(_, _, s)| s))
}

fn file_subsystem_account_question(ledger: &mut Ledger, subsystem: &str) -> Result<String> {
    let qid = ledger.next_id("q")?;
    let current_base = ledger.latest_base()?.map(|b| b.0);
    let mut ev = json!({
        "id": qid,
        "kind": "account",
        "statement": format!("Account for subsystem {subsystem}: compare what must happen with what stored trials show"),
        "pool": subsystem,
        "class": "private",
        "origin": "scheduler",
        "card_allowance": 3,
        "state": "open",
        "sources": [],
    });
    if let Some(b) = current_base {
        ev["base"] = json!(b);
    }
    if let Some(goal) = goal_for_new_question(ledger, None)? {
        ev["goal"] = json!(goal);
    }
    ledger.append("question.created", "runner", ev)?;
    Ok(qid)
}

fn find_unpriced_build_questions(
    ledger: &Ledger,
    skipped: &BTreeSet<String>,
    assigned: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<String>> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT id FROM question \
             WHERE kind = 'build' AND price IS NULL AND state = 'open' \
             ORDER BY COALESCE(target, 0.0) DESC, created_at ASC, id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    let mut out = Vec::new();
    for id in ids {
        if skipped.contains(&id) {
            continue;
        }
        // Unpriced build gets ONE builder, not two (`05 §3.1` & `§3.3`).
        let active =
            count_active_or_waiting_legs(ledger, &id)? + assigned.get(&id).map_or(0, Vec::len);
        if active == 0 {
            out.push(id);
        }
    }
    Ok(out)
}

fn is_all_hands_question(ledger: &Ledger, q: &QuestionRow, threshold: f64) -> Result<bool> {
    let Some(ref pid) = q.price else {
        return Ok(false);
    };
    let val: Option<f64> = ledger
        .connection()
        .query_row(
            "SELECT value FROM claim \
             WHERE id = ?1 AND kind = 'price' AND origin = 'measured' AND stale = 0 AND withdrawn = 0",
            [pid],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .flatten();
    let is_fresh = verify_question_price_not_stale(ledger, &q.id)?.is_ok();
    Ok(is_fresh && val.is_some_and(|v| v >= threshold))
}

fn count_active_or_waiting_legs(ledger: &Ledger, question_id: &str) -> Result<usize> {
    let n: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM leg \
             WHERE question = ?1 AND state IN ('starting', 'running', 'waiting')",
            [question_id],
            |r| r.get(0),
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(n.max(0) as usize)
}

fn count_all_legs(ledger: &Ledger, question_id: &str) -> Result<usize> {
    let n: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM leg WHERE question = ?1",
            [question_id],
            |r| r.get(0),
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(n.max(0) as usize)
}

fn active_families_on_question(ledger: &Ledger, question_id: &str) -> Result<BTreeSet<String>> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT DISTINCT family FROM leg \
             WHERE question = ?1 AND state IN ('starting', 'running', 'waiting')",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows = stmt
        .query_map([question_id], |r| r.get::<_, String>(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    Ok(rows.into_iter().collect())
}

/// Find the families that authored the source pieces or cards of a `combine` question (D26).
fn author_families_for_combine(ledger: &Ledger, q: &QuestionRow) -> Result<BTreeSet<String>> {
    let mut authors = BTreeSet::new();
    for src in &q.sources {
        // Source may be a claim (`c...` card -> leg -> family)
        if let Some(fam) = ledger
            .connection()
            .query_row(
                "SELECT l.family FROM claim c JOIN leg l ON c.leg = l.id WHERE c.id = ?1 LIMIT 1",
                [src],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        {
            authors.insert(fam);
        }
        // Or source may be a piece (`p...` -> question -> leg -> family)
        let mut pstmt = ledger
            .connection()
            .prepare(
                "SELECT DISTINCT l.family \
                 FROM piece p JOIN leg l ON l.question = p.question \
                 WHERE p.id = ?1",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let pfams: Vec<String> = pstmt
            .query_map([src], |r| r.get::<_, String>(0))
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        authors.extend(pfams);
    }
    Ok(authors)
}

/// Evaluate D16 search guard (`05-work-lifecycle.md` §3.4):
/// After `limit` legs (3 normally, 4 on D17) on one question without a kept gain:
/// 1. Change family (to a cleared family that hasn't yet worked on the question),
/// 2. Else change design (forbidding tried forms),
/// 3. Else move to next question (or `BlockPinned` if owner-pinned).
fn evaluate_d16(
    ledger: &Ledger,
    q: &QuestionRow,
    limit: usize,
    providers: &[ProviderSlot],
) -> Result<(D16Action, Option<String>, Vec<String>)> {
    if q.kind != "build" {
        return Ok((D16Action::None, None, Vec::new()));
    }

    // Check if the question already has a kept gain (`accepted` or `rider` verdict).
    let kept_count: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM verdict v JOIN series s ON v.series = s.id \
             WHERE s.question = ?1 AND v.outcome IN ('accepted', 'rider')",
            [&q.id],
            |r| r.get(0),
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    if kept_count > 0 {
        return Ok((D16Action::None, None, Vec::new()));
    }

    // Count ended legs that count toward D16 (excluding QUOTA, THROTTLE, CONTEXT).
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT id, family, end_class, ended_at, result_hash \
             FROM leg \
             WHERE question = ?1 AND state IN ('closed', 'lost') \
             ORDER BY started_at ASC, id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    type EndedLeg = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let ended_legs: Vec<EndedLeg> = stmt
        .query_map([&q.id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    let allowed_families: BTreeSet<String> = providers
        .iter()
        .filter(|p| p.allows_class(q.class, q.sealed_to.as_deref()))
        .map(|p| p.family.clone())
        .collect();

    let mut qualifying_count = 0usize;
    let mut tried_families: BTreeSet<String> = BTreeSet::new();
    let mut first_full_coverage_count: Option<usize> = None;
    let mut last_leg_end: Option<String> = None;

    for (_lid, fam, end_class, ended_at, result) in &ended_legs {
        if matches!(
            end_class.as_deref(),
            Some("QUOTA") | Some("THROTTLE") | Some("CONTEXT") | Some("AUTH") | Some("DENIED")
        ) {
            continue;
        }
        if let Some(hash) = result {
            if ended_on_judge_issue(ledger, hash)? {
                continue;
            }
        }
        qualifying_count += 1;
        tried_families.insert(fam.clone());
        if first_full_coverage_count.is_none()
            && !allowed_families.is_empty()
            && allowed_families.iter().all(|f| tried_families.contains(f))
        {
            first_full_coverage_count = Some(qualifying_count);
        }
        if let Some(ea) = ended_at {
            if last_leg_end.as_ref().is_none_or(|prev| ea > prev) {
                last_leg_end = Some(ea.clone());
            }
        }
    }

    if qualifying_count < limit {
        return Ok((D16Action::None, None, Vec::new()));
    }

    // If a new base, new measured price on this question/pool, or new non-guessed fact touching
    // this question/pool arrived AFTER the last ended leg, D16 resets (`05 §3.4`).
    if let Some(ref last_end) = last_leg_end {
        let newer_base: i64 = ledger
            .connection()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM base WHERE since > ?1)",
                [last_end],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if newer_base != 0 {
            return Ok((D16Action::None, None, Vec::new()));
        }

        let newer_price: i64 = ledger
            .connection()
            .query_row(
                "SELECT EXISTS( \
                    SELECT 1 FROM claim \
                    WHERE kind = 'price' AND origin = 'measured' \
                      AND stale = 0 AND withdrawn = 0 AND added_at > ?1 \
                      AND (id = ?2 OR (?3 IS NOT NULL AND lower(COALESCE(pool, '')) = lower(?3))) \
                 )",
                params![last_end, q.price, q.pool],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if newer_price != 0 {
            return Ok((D16Action::None, None, Vec::new()));
        }

        let newer_fact: i64 = ledger
            .connection()
            .query_row(
                "SELECT EXISTS( \
                    SELECT 1 FROM claim \
                    WHERE kind = 'fact' AND origin <> 'guessed' \
                      AND withdrawn = 0 AND embargo IS NULL AND added_at > ?1 \
                      AND (?2 IS NOT NULL AND lower(COALESCE(pool, '')) = lower(?2)) \
                 )",
                params![last_end, q.pool],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if newer_fact != 0 {
            return Ok((D16Action::None, None, Vec::new()));
        }
    }

    // Step 1: Try a cleared family that has NOT yet worked on this question.
    // Prefer an untried cleared family with a free session; if an untried cleared available
    // family exists but is currently busy, still request `ChangeFamily` so we wait for it
    // instead of prematurely falling through to `ChangeDesign` / `MoveToNextQuestion`!
    let untried_free = providers
        .iter()
        .find(|p| {
            p.free_sessions() > 0
                && p.allows_class(q.class, q.sealed_to.as_deref())
                && !tried_families.contains(&p.family)
        })
        .map(|p| p.family.clone());

    if let Some(fam) = untried_free {
        return Ok((
            D16Action::ChangeFamily {
                family: fam.clone(),
            },
            Some(fam),
            Vec::new(),
        ));
    }

    let untried_busy = providers
        .iter()
        .find(|p| {
            p.available
                && p.allows_class(q.class, q.sealed_to.as_deref())
                && !tried_families.contains(&p.family)
        })
        .map(|p| p.family.clone());

    if let Some(fam) = untried_busy {
        return Ok((
            D16Action::ChangeFamily {
                family: fam.clone(),
            },
            Some(fam),
            Vec::new(),
        ));
    }

    // Step 2: Change design (forbidding tried forms) purely derived from ended legs in the ledger
    // (zero direct SQLite writes; survives `Ledger::rebuild()` deterministically).
    // Once all cleared families have been covered and `qualifying_count == max(limit, cov)`,
    // allow one design-change leg; if a subsequent leg also ends without kept gain
    // (`qualifying_count > max(limit, cov)`), escalate to Step 3 (`BlockPinned` / `MoveToNextQuestion`).
    let tried_forms = collect_tried_forms(ledger, q)?;
    let design_trigger_count = first_full_coverage_count.map_or(limit, |cov| cov.max(limit));
    if qualifying_count <= design_trigger_count {
        return Ok((
            D16Action::ChangeDesign {
                forbidden_forms: tried_forms.clone(),
            },
            None,
            tried_forms,
        ));
    }

    // Step 3: Nothing left to change -> block if pinned, else move to next question.
    if q.pinned {
        Ok((D16Action::BlockPinned, None, tried_forms))
    } else {
        Ok((D16Action::MoveToNextQuestion, None, tried_forms))
    }
}

/// A leg that ended `blocked` on an issue about the judge says nothing about the question
/// (`05 §5.6` and §10.4).
fn ended_on_judge_issue(ledger: &Ledger, result_hash: &str) -> Result<bool> {
    let Ok(bytes) = ledger.read_blob(result_hash) else {
        return Ok(false);
    };
    let result: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let (Some("blocked"), Some(issue)) = (result["answer"].as_str(), result["issue"].as_str())
    else {
        return Ok(false);
    };
    ledger
        .connection()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM claim WHERE id = ?1 AND kind = 'issue')",
            [issue.trim()],
            |r| r.get(0),
        )
        .map_err(|e| BenchError::Core(HxCoreError::Sql(e)))
}

fn collect_tried_forms(ledger: &Ledger, q: &QuestionRow) -> Result<Vec<String>> {
    let mut forms = Vec::new();
    // Closures on the same pool or citing legs of this question.
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT DISTINCT form FROM claim \
             WHERE kind = 'closure' AND form IS NOT NULL \
               AND (pool = ?1 OR leg IN (SELECT id FROM leg WHERE question = ?2)) \
             ORDER BY form ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows: Vec<String> = stmt
        .query_map(params![q.pool, q.id], |r| r.get(0))
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    forms.extend(rows);

    // Also include prior leg commits/ids if no explicit closure form names them yet.
    if forms.is_empty() {
        let mut lstmt = ledger
            .connection()
            .prepare(
                "SELECT id, COALESCE(commit_hash, base_commit) FROM leg \
                 WHERE question = ?1 AND state IN ('closed', 'lost') ORDER BY id ASC",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        let leg_forms: Vec<String> = lstmt
            .query_map([&q.id], |r| {
                Ok(format!(
                    "prior leg {} commit {}",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?
                ))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        forms.extend(leg_forms);
    }
    Ok(forms)
}

/// D19: If `q` rests on a claim/fact that 3 other non-closed questions already rest on,
/// and no closed independent probe exists for that fact, file one `account` probe
/// (`origin = "scheduler"`) and return `Ok(Some(probe_qid))` so `q` waits until it closes.
fn check_or_file_d19_probe(
    ledger: &mut Ledger,
    q: &QuestionRow,
    require_charter: bool,
) -> Result<Option<String>> {
    let my_facts = facts_question_rests_on(ledger, &q.sources, q.price.as_deref())?;
    if my_facts.is_empty() {
        return Ok(None);
    }

    // Load all OTHER non-closed questions (excluding scheduler probes themselves).
    let others: Vec<(String, Vec<String>, Option<String>)> = {
        let mut stmt = ledger
            .connection()
            .prepare(
                "SELECT id, sources, price FROM question \
                 WHERE state <> 'closed' AND id <> ?1 \
                   AND NOT (kind = 'account' AND COALESCE(pool, '') LIKE 'probe:%')",
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        let rows = stmt
            .query_map([&q.id], |r| {
                let id: String = r.get(0)?;
                let srcs_str: String = r.get(1)?;
                let price: Option<String> = r.get(2)?;
                let srcs: Vec<String> = serde_json::from_str(&srcs_str).unwrap_or_default();
                Ok((id, srcs, price))
            })
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        rows
    };

    for fact_id in my_facts {
        let mut resting_count = 0usize;
        for (_oid, o_srcs, o_price) in &others {
            let o_facts = facts_question_rests_on(ledger, o_srcs, o_price.as_deref())?;
            if o_facts.contains(&fact_id) {
                resting_count += 1;
            }
        }
        if resting_count < D19_SHARED_FACT_THRESHOLD {
            continue;
        }

        // Check whether a probe already exists for this fact.
        let probe_pool = format!("probe:{fact_id}");
        let existing_probe: Option<(String, String)> = ledger
            .connection()
            .query_row(
                "SELECT id, state FROM question \
                 WHERE kind = 'account' AND pool = ?1 \
                 ORDER BY created_at DESC, id DESC LIMIT 1",
                [&probe_pool],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

        // The probe of a goal that lets no leg start would keep this question waiting for ever.
        let existing_probe = match existing_probe {
            Some((pid, state))
                if require_charter
                    && state != "closed"
                    && refusal_of_question(ledger, &pid, "account")?.is_some() =>
            {
                None
            }
            other => other,
        };

        match existing_probe {
            Some((_pid, state)) if state == "closed" => {
                // Fact was already independently probed!
                continue;
            }
            Some((pid, _open_state)) => {
                // Probe exists and is still open/active/waiting: 4th question must wait!
                return Ok(Some(pid));
            }
            None => {
                // File one independent `account` probe (`origin = "scheduler"`),
                // inheriting strictest `(class, sealed_to)` from fact and question.
                let (fact_class, fact_sealed_to): (String, Option<String>) = ledger
                    .connection()
                    .query_row(
                        "SELECT class, sealed_to FROM claim WHERE id = ?1",
                        [&fact_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
                    .unwrap_or_else(|| ("private".to_string(), None));
                let Some((probe_class, probe_sealed_to)) = combine_strictest_class(
                    &fact_class,
                    fact_sealed_to.as_deref(),
                    q.class.as_str(),
                    q.sealed_to.as_deref(),
                ) else {
                    continue;
                };
                let pid = ledger.next_id("q")?;
                let mut ev = json!({
                    "id": pid,
                    "kind": "account",
                    "statement": format!(
                        "Independently verify fact {fact_id} without reusing its evidence (D19: 3 open questions rest on it)"
                    ),
                    "pool": probe_pool,
                    "class": probe_class,
                    "origin": "scheduler",
                    "card_allowance": 3,
                    "state": "open",
                    "sources": [fact_id],
                });
                if let Some(st) = probe_sealed_to {
                    ev["sealed_to"] = json!(st);
                }
                if let Some(ref b) = q.base {
                    ev["base"] = json!(b);
                }
                if let Some(goal) = goal_for_new_question(ledger, Some(&q.id))? {
                    ev["goal"] = json!(goal);
                }
                ledger.append("question.created", "runner", ev)?;
                return Ok(Some(pid));
            }
        }
    }

    Ok(None)
}

fn facts_question_rests_on(
    ledger: &Ledger,
    sources: &[String],
    price_id: Option<&str>,
) -> Result<BTreeSet<String>> {
    let mut facts = BTreeSet::new();
    for s in sources {
        if s.starts_with('c') {
            facts.insert(s.clone());
        }
    }
    if let Some(pid) = price_id {
        if let Some(ev_str) = ledger
            .connection()
            .query_row("SELECT evidence FROM claim WHERE id = ?1", [pid], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        {
            if let Ok(ev_list) = serde_json::from_str::<Vec<String>>(&ev_str) {
                for item in ev_list {
                    if item.starts_with('c') {
                        facts.insert(item);
                    }
                }
            }
        }
    }
    Ok(facts)
}

fn find_provider_index(
    providers: &[ProviderSlot],
    class: PrivacyClass,
    sealed_to: Option<&str>,
    avoid_families: &BTreeSet<String>,
    required_family: Option<&str>,
    prefer_open_only: bool,
) -> Option<usize> {
    let mut candidates: Vec<(usize, &ProviderSlot)> = providers
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            p.free_sessions() > 0
                && p.allows_class(class, sealed_to)
                && !avoid_families.contains(&p.family)
                && required_family.is_none_or(|rf| p.family == rf)
        })
        .collect();

    if candidates.is_empty() {
        return None;
    }

    // For `open` lifts, prefer an `open`-only provider (like Gemini) so `private`-cleared families stay free for private builds.
    candidates.sort_by_key(|(_, p)| {
        let open_pref = if prefer_open_only {
            if p.clearance == Clearance::Open {
                0
            } else {
                1
            }
        } else {
            0
        };
        (open_pref, p.active_sessions, p.family.clone())
    });

    candidates.first().map(|(i, _)| *i)
}

fn compute_median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1] + sorted[mid]) / 2.0)
    }
}
