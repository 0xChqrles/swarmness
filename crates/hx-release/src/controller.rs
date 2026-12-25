//! Release state machine (`staged > approved > sent > accepted | refused | unknown`),
//! D41 readiness preconditions, all 7 send guards, crash-safe write-ahead persistence,
//! lost-reply public-list reconciliation, post-release class lowering & immediate redraw,
//! bar-moved handler (D17), credential isolation check, and M3-T02 public history replay
//! (`docs/spec/08-privacy-and-release.md` §9–§12, M3-06, M3-07, M3-08).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use hx_core::Ledger;
use hx_judge::LiveBar;

use crate::approval::{
    evaluate_approval_live, expire_release_if_needed, ApprovalEvaluation, ApprovalSource,
};
use crate::error::{ReleaseError, Result};
use crate::export::ExportReport;
use crate::mock_server::{
    MockOfficialServer, OfficialBackend, OfficialListItem, OfficialReadResponse,
    OfficialSubmitResponse, OfficialWaitResponse,
};
use crate::panel::{record_prediction, record_prediction_result};
use crate::rule::{
    evaluate_release_rule, OfficialRunObservation, Recommendation, ReleaseRuleDecision,
    ReleaseRuleInput,
};

/// States of a release record (`docs/spec/08-privacy-and-release.md` §10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseState {
    Staged,
    Approved,
    Sent,
    Accepted,
    Refused,
    Unknown,
}

impl ReleaseState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Staged => "staged",
            Self::Approved => "approved",
            Self::Sent => "sent",
            Self::Accepted => "accepted",
            Self::Refused => "refused",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "staged" => Ok(Self::Staged),
            "approved" => Ok(Self::Approved),
            "sent" => Ok(Self::Sent),
            "accepted" => Ok(Self::Accepted),
            "refused" => Ok(Self::Refused),
            "unknown" => Ok(Self::Unknown),
            other => Err(ReleaseError::InvalidInput(format!(
                "unknown release state '{other}'"
            ))),
        }
    }
}

/// Snapshot of a `release` row in the ledger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseRecord {
    pub id: String,
    pub tree: String,
    pub state: ReleaseState,
    pub chance: Option<f64>,
    pub export_report_hash: Option<String>,
    pub official_id: Option<String>,
    pub result: Option<Value>,
    pub changed_at: String,
}

/// Preconditions required to stage a release (D41, D23, Spec 08 §9).
#[derive(Debug, Clone)]
pub struct StagePreconditions {
    /// Precondition 1a: tree is the confirmed champion.
    pub is_champion: bool,
    /// Precondition 1b: lineage is calibrated on this evaluator.
    pub lineage_calibrated: bool,
    /// Precondition 2: export filter passed and its report blob is stored in ledger.
    pub export_report_hash: String,
    /// Precondition 3 (D41): a second run is staged.
    pub second_run_staged: bool,
    /// Precondition 4 (D41): a port of the remaining private pieces is prepared.
    pub remaining_pieces_port_prepared: bool,
    /// Precondition 5 (D41): the owner, or an armed approval, is available for 2 hours.
    pub owner_or_armed_available_2h: bool,
    /// Optional prediction metadata stored before official results arrive.
    pub lineage: String,
    pub evaluator_id: String,
    pub predicted_mean: Option<f64>,
    pub prediction_error: Option<f64>,
    pub calibration_id: Option<String>,
    pub initial_chance: Option<f64>,
}

/// Optional deterministic crash injection points to test `kill -9` recovery in EVERY state (M3-06).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashPoint {
    /// Crash right after write-ahead `state = sent` is persisted, BEFORE `official submit` is called.
    AfterSentBeforeSubmit,
    /// Crash right after `official submit` reaches server and returns, BEFORE reply is persisted.
    AfterSubmitBeforeReplyPersist,
}

/// Configuration for [`ReleaseController`].
#[derive(Debug, Clone)]
pub struct ControllerConfig {
    pub evaluator_id: String,
    pub max_in_flight: u32,
    pub min_seconds_between_calls: u64,
    /// Optional sliding window rate limit `(max_calls, window_secs)` enforced before any backend call.
    pub window_rate_limit: Option<(usize, u64)>,
    /// Whether the main evaluation card is currently available (D25).
    pub card_available: bool,
}

impl Default for ControllerConfig {
    fn default() -> Self {
        Self {
            evaluator_id: "eval-1".to_string(),
            max_in_flight: 1,
            min_seconds_between_calls: 60,
            window_rate_limit: None,
            card_available: true,
        }
    }
}

/// Outcome of one [`ReleaseController::try_send`] attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SendOutcome {
    Accepted {
        release_id: String,
        official_id: String,
        decision: ReleaseRuleDecision,
    },
    RefusedByOfficial {
        release_id: String,
        reason: String,
        decision: ReleaseRuleDecision,
    },
    UnknownReply {
        release_id: String,
        decision: ReleaseRuleDecision,
    },
    BlockedByGuard {
        release_id: String,
        guard: String,
        reason: String,
        decision: Option<ReleaseRuleDecision>,
    },
    SimulatedCrash {
        release_id: String,
        point: String,
    },
}

/// Outcome of reconciling an `unknown` (or crash-recovered `sent`) release against the public list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnknownResolution {
    FoundAccepted {
        release_id: String,
        official_id: String,
    },
    StillSearching {
        release_id: String,
        polls_completed: usize,
        queue_length: usize,
    },
    NotFoundReturnedTo {
        release_id: String,
        state: ReleaseState,
    },
    RateLimited {
        release_id: String,
    },
}

/// Loads a `release` row from the ledger by ID.
pub fn load_release(ledger: &Ledger, release_id: &str) -> Result<Option<ReleaseRecord>> {
    #[allow(clippy::type_complexity)]
    let row: Option<(
        String,
        String,
        String,
        Option<f64>,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    )> = ledger
        .connection()
        .query_row(
            "SELECT id, tree, state, chance, export_report_hash, official_id, result, changed_at \
             FROM release WHERE id = ?1",
            [release_id],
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
    let Some((id, tree, state_s, chance, export_report_hash, official_id, result_s, changed_at)) =
        row
    else {
        return Ok(None);
    };
    let result = match result_s {
        Some(s) => Some(serde_json::from_str(&s)?),
        None => None,
    };
    Ok(Some(ReleaseRecord {
        id,
        tree,
        state: ReleaseState::parse(&state_s)?,
        chance,
        export_report_hash,
        official_id,
        result,
        changed_at,
    }))
}

/// Counts how many prior official runs (`sent`, `accepted`, `unknown`) already exist for `tree_hash`.
pub fn count_submitted_runs_for_tree(ledger: &Ledger, tree_hash: &str) -> Result<usize> {
    let count: i64 = ledger.connection().query_row(
        "SELECT COUNT(*) FROM release WHERE tree = ?1 AND state IN ('sent', 'accepted', 'unknown')",
        [tree_hash],
        |r| r.get(0),
    )?;
    Ok(count.max(0) as usize)
}

/// Stages a new release record after checking ALL 5 preconditions of Spec 08 §9 (D41, D23).
pub fn stage_release(
    ledger: &mut Ledger,
    tree_hash: &str,
    pre: &StagePreconditions,
) -> Result<ReleaseRecord> {
    if tree_hash.trim().is_empty() {
        return Err(ReleaseError::GuardFailed {
            guard: "precondition_1".to_string(),
            reason: "tree_hash must not be empty".to_string(),
        });
    }
    if ledger.is_never_exact(tree_hash)? {
        return Err(ReleaseError::GuardFailed {
            guard: "precondition_1".to_string(),
            reason: format!("marked_ceiling: tree '{tree_hash}' is permanently marked never_exact"),
        });
    }
    if !pre.is_champion {
        return Err(ReleaseError::GuardFailed {
            guard: "precondition_1".to_string(),
            reason: "tree is not the confirmed champion".to_string(),
        });
    }
    if !pre.lineage_calibrated {
        return Err(ReleaseError::GuardFailed {
            guard: "precondition_1".to_string(),
            reason: format!("lineage '{}' is not calibrated (D23)", pre.lineage),
        });
    }
    if pre.export_report_hash.trim().is_empty()
        || ledger.read_blob(&pre.export_report_hash).is_err()
    {
        return Err(ReleaseError::GuardFailed {
            guard: "precondition_2".to_string(),
            reason: "export filter report blob is missing or unreadable".to_string(),
        });
    }
    if !pre.second_run_staged {
        return Err(ReleaseError::GuardFailed {
            guard: "precondition_3_d41".to_string(),
            reason: "D41 readiness failed: a second run is not staged".to_string(),
        });
    }
    if !pre.remaining_pieces_port_prepared {
        return Err(ReleaseError::GuardFailed {
            guard: "precondition_4_d41".to_string(),
            reason: "D41 readiness failed: port of remaining private pieces is not prepared"
                .to_string(),
        });
    }
    if !pre.owner_or_armed_available_2h {
        return Err(ReleaseError::GuardFailed {
            guard: "precondition_5_d41".to_string(),
            reason:
                "D41 readiness failed: owner or armed approval is not available for next 2 hours"
                    .to_string(),
        });
    }

    let release_id = ledger.next_id("r")?;
    let mut data = json!({
        "id": release_id,
        "tree": tree_hash,
        "state": "staged",
        "export_report": pre.export_report_hash,
    });
    if let (Some(obj), Some(ch)) = (data.as_object_mut(), pre.initial_chance) {
        obj.insert("chance".to_string(), json!(ch));
    }

    ledger.append("release.changed", "release", data)?;

    if let (Some(mean), Some(err)) = (pre.predicted_mean, pre.prediction_error) {
        let _ = record_prediction(
            ledger,
            "release",
            tree_hash,
            &pre.lineage,
            &pre.evaluator_id,
            mean,
            err,
            pre.calibration_id.as_deref(),
            Some(&release_id),
        )?;
    }

    load_release(ledger, &release_id)?.ok_or_else(|| {
        ReleaseError::InvalidInput(format!("failed to reload staged release '{release_id}'"))
    })
}

/// Verifies credential file isolation (M3-06): the submission credential file
/// must lie outside the worker zone and, on Unix, must not be readable by group or others.
pub fn verify_credential_file_isolated(cred_path: &Path, worker_zone_root: &Path) -> Result<()> {
    let meta = std::fs::metadata(cred_path)?;
    if !meta.is_file() {
        return Err(ReleaseError::GuardFailed {
            guard: "credential_isolation".to_string(),
            reason: "credential path is not a regular file".to_string(),
        });
    }
    if let (Ok(canon_cred), Ok(canon_worker)) = (
        std::fs::canonicalize(cred_path),
        std::fs::canonicalize(worker_zone_root),
    ) {
        if canon_cred.starts_with(&canon_worker) {
            return Err(ReleaseError::GuardFailed {
                guard: "credential_isolation".to_string(),
                reason: "credential file must never reside inside worker zone".to_string(),
            });
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if (mode & 0o077) != 0 {
            return Err(ReleaseError::GuardFailed {
                guard: "credential_isolation".to_string(),
                reason: format!(
                    "credential file permissions {mode:04o} expose file to group/other (must be 0600 or 0400)"
                ),
            });
        }
    }
    Ok(())
}

/// Ledger `state` key prefix for persisted `unknown` release search metadata.
const RELEASE_UNKNOWN_STATE_PREFIX: &str = "release_unknown:";

/// Minimum number of public-list search polls required before an `unknown` release
/// may leave `unknown` without being found (never flip on a single poll).
pub const MIN_UNKNOWN_SEARCH_POLLS: usize = 2;

/// Minimum queue-turnover duration per queued item (seconds) required before an
/// `unknown` release may leave `unknown` without being found.
pub const UNKNOWN_QUEUE_TURNOVER_SECS_PER_ITEM: i64 = 60;

#[derive(Debug, Clone)]
struct PendingPacedRead {
    release_id: String,
    read_at: DateTime<Utc>,
    live: OfficialReadResponse,
    bar_ev_seq: u64,
}

#[derive(Debug, Clone)]
struct PersistedUnknownState {
    unknown_since: DateTime<Utc>,
    polls_completed: usize,
    max_queue_seen: usize,
    resolved: bool,
}

/// The release state machine controller (M3-06, M3-08).
pub struct ReleaseController {
    pub config: ControllerConfig,
    call_timestamps: Vec<DateTime<Utc>>,
    hydrated: bool,
    pending_paced_read: Option<PendingPacedRead>,
}

impl ReleaseController {
    pub fn new(config: ControllerConfig) -> Self {
        Self {
            config,
            call_timestamps: Vec::new(),
            hydrated: false,
            pending_paced_read: None,
        }
    }

    /// Constructs a [`ReleaseController`] and hydrates its backend call timestamps
    /// from the ledger's `bar.read` and `release.changed` events so rate limits
    /// survive process restarts.
    pub fn from_ledger(config: ControllerConfig, ledger: &Ledger) -> Result<Self> {
        let mut ctrl = Self::new(config);
        ctrl.hydrate_from_ledger(ledger)?;
        Ok(ctrl)
    }

    /// Loads past official backend call timestamps from ledger `bar.read` and
    /// `release.changed` (`state = sent`) events so rate limits survive restarts.
    pub fn hydrate_from_ledger(&mut self, ledger: &Ledger) -> Result<()> {
        let mut hydrated_ts: Vec<DateTime<Utc>> = Vec::new();
        for ev in ledger.all_events()? {
            let is_backend_call = match ev.event_type.as_str() {
                "bar.read" => true,
                "release.changed" => ev.data.get("state").and_then(Value::as_str) == Some("sent"),
                _ => false,
            };
            if !is_backend_call {
                continue;
            }
            let ts_str = ev
                .data
                .get("called_at")
                .and_then(Value::as_str)
                .unwrap_or(ev.ts.as_str());
            if let Ok(dt) = DateTime::parse_from_rfc3339(ts_str) {
                hydrated_ts.push(dt.with_timezone(&Utc));
            }
        }
        for ts in hydrated_ts {
            if !self.call_timestamps.contains(&ts) {
                self.call_timestamps.push(ts);
            }
        }
        self.call_timestamps.sort();
        self.hydrated = true;
        Ok(())
    }

    fn ensure_hydrated(&mut self, ledger: &Ledger) -> Result<()> {
        if !self.hydrated {
            self.hydrate_from_ledger(ledger)?;
        }
        Ok(())
    }

    /// Returns whether a call to the official backend at `now` is permitted by
    /// the pack's call-rate limits (`min_seconds_between_calls` and `window_rate_limit`).
    pub fn can_call_official(
        &self,
        now: DateTime<Utc>,
        calls_needed: usize,
    ) -> std::result::Result<(), String> {
        if self.config.min_seconds_between_calls > 0 {
            if let Some(&last) = self.call_timestamps.last() {
                let elapsed = (now - last).num_seconds();
                if elapsed < self.config.min_seconds_between_calls as i64 {
                    return Err(format!(
                        "min_seconds_between_calls={} not elapsed ({elapsed}s since last call)",
                        self.config.min_seconds_between_calls
                    ));
                }
            }
        }
        if let Some((max_calls, window_secs)) = self.config.window_rate_limit {
            let window_start = now - Duration::seconds(window_secs as i64);
            let recent = self
                .call_timestamps
                .iter()
                .filter(|&&t| t >= window_start && t <= now)
                .count();
            if recent + calls_needed > max_calls {
                return Err(format!(
                    "window_rate_limit exceeded ({recent} + {calls_needed} > {max_calls} in {window_secs}s)"
                ));
            }
        }
        Ok(())
    }

    fn note_backend_call(&mut self, now: DateTime<Utc>) {
        self.call_timestamps.push(now);
        self.call_timestamps.sort();
    }

    /// Attempts to send an approved release, enforcing ALL 7 send guards of Spec 08 §9:
    /// 1. Live approval bound to exact tree hash, unexpired, condition true on live `P_now`.
    /// 2. D39 release rule recommends this tree NOW (never below 50%).
    /// 3. Live bar & step read directly from `backend.read(now)` (never local file).
    /// 4. In-flight count from live public list `< max_in_flight`.
    /// 5. Call-rate limit respected before EVERY backend call.
    /// 6. Acceptances not frozen (D21) and card available (D25).
    /// 7. Never repeating unchanged tree below threshold; never sending in `unknown`/`sent`/`accepted`/`refused`.
    #[allow(clippy::too_many_arguments)]
    pub fn try_send<B: OfficialBackend>(
        &mut self,
        ledger: &mut Ledger,
        backend: &mut B,
        release_id: &str,
        staged_tree_dir: &Path,
        notes_path: &Path,
        mut rule_input: ReleaseRuleInput,
        exclusive_runs_allowed: usize,
        now: DateTime<Utc>,
        crash_point: Option<CrashPoint>,
    ) -> Result<SendOutcome> {
        self.ensure_hydrated(ledger)?;

        let Some(rec) = load_release(ledger, release_id)? else {
            return Ok(SendOutcome::BlockedByGuard {
                release_id: release_id.to_string(),
                guard: "state".to_string(),
                reason: format!("release '{release_id}' not found"),
                decision: None,
            });
        };

        // Never send in unknown, sent, accepted, refused, or unapproved staged state.
        if rec.state == ReleaseState::Unknown {
            return Ok(SendOutcome::BlockedByGuard {
                release_id: rec.id,
                guard: "unknown_no_blind_retry".to_string(),
                reason: "release is in state 'unknown': must search public list before any retry"
                    .to_string(),
                decision: None,
            });
        }
        if matches!(
            rec.state,
            ReleaseState::Sent | ReleaseState::Accepted | ReleaseState::Refused
        ) {
            return Ok(SendOutcome::BlockedByGuard {
                release_id: rec.id,
                guard: "state".to_string(),
                reason: format!(
                    "release is already in state '{}' and cannot be sent again",
                    rec.state.as_str()
                ),
                decision: None,
            });
        }

        // Expire stale approval before sending.
        if expire_release_if_needed(ledger, release_id, now)? {
            return Ok(SendOutcome::BlockedByGuard {
                release_id: rec.id,
                guard: "guard_1_approval".to_string(),
                reason: "approval_expired: release returned to staged".to_string(),
                decision: None,
            });
        }

        // Guard 6: acceptances not frozen (D21) and card available (D25).
        if is_evaluator_frozen(ledger, &self.config.evaluator_id)? {
            return Ok(SendOutcome::BlockedByGuard {
                release_id: rec.id,
                guard: "guard_6_freeze".to_string(),
                reason: format!(
                    "acceptances are frozen on evaluator '{}' (D21)",
                    self.config.evaluator_id
                ),
                decision: None,
            });
        }
        if !self.config.card_available {
            return Ok(SendOutcome::BlockedByGuard {
                release_id: rec.id,
                guard: "guard_6_card_taken".to_string(),
                reason: "main evaluation card is taken (D25)".to_string(),
                decision: None,
            });
        }

        // Guard 5: check call-rate limit BEFORE any backend call!
        if let Err(reason) = self.can_call_official(now, 1) {
            return Ok(SendOutcome::BlockedByGuard {
                release_id: rec.id,
                guard: "guard_5_call_rate".to_string(),
                reason,
                decision: None,
            });
        }

        // Guard 3: read live bar, step, in_flight, and public list right now (NEVER local file!).
        // When `min_seconds_between_calls > 0`, a previous `try_send` call at `t_read` may have
        // already performed the live read and returned a real pacing wait so that `submit` can
        // now proceed at `now >= t_read + min_seconds_between_calls` without fabricating a
        // future timestamp.
        let max_paced_age_s = ((self.config.min_seconds_between_calls as i64) * 2).max(120);
        let reused_paced = match self.pending_paced_read.take() {
            Some(p)
                if p.release_id == rec.id
                    && self.config.min_seconds_between_calls > 0
                    && (now - p.read_at).num_seconds()
                        >= self.config.min_seconds_between_calls as i64
                    && (now - p.read_at).num_seconds() <= max_paced_age_s =>
            {
                Some(p)
            }
            _ => None,
        };

        let (live, bar_ev_seq, read_was_fresh_this_call): (OfficialReadResponse, u64, bool) =
            if let Some(p) = reused_paced {
                (p.live, p.bar_ev_seq, false)
            } else {
                let live: OfficialReadResponse = backend.read(now)?;
                self.note_backend_call(now);
                let bar_ev = ledger.append(
                    "bar.read",
                    "release",
                    json!({
                        "bar": live.bar,
                        "step": live.step,
                        "in_flight": live.in_flight,
                        "called_at": now.to_rfc3339(),
                    }),
                )?;
                (live, bar_ev.seq, true)
            };

        // Update rule input with LIVE bar, step, bar record ID, and live public runs!
        rule_input.live_bar = Some(LiveBar {
            bar: live.bar,
            step: live.step,
        });
        rule_input.bar_record_id = format!("ev:{bar_ev_seq}");
        rule_input.public_runs = live_items_to_observations(&live.items);
        rule_input.now = now;

        // Recompute D39 release rule with the live bar and step.
        let decision = evaluate_release_rule(&rule_input)?;

        // Guard 4: in-flight limit read from live public list.
        if live.in_flight >= self.config.max_in_flight {
            return Ok(SendOutcome::BlockedByGuard {
                release_id: rec.id,
                guard: "guard_4_in_flight".to_string(),
                reason: format!(
                    "in_flight={} >= max_in_flight={}",
                    live.in_flight, self.config.max_in_flight
                ),
                decision: Some(decision),
            });
        }

        // Guard 1: live approval bound to THIS exact tree hash, unexpired at `now`,
        // condition true on live P_now!
        let prior_runs = count_submitted_runs_for_tree(ledger, &rec.tree)?;
        let approval_eval = evaluate_approval_live(
            ledger,
            release_id,
            &rec.tree,
            decision.p_now,
            prior_runs,
            exclusive_runs_allowed,
            now,
        )?;
        let (approval_source, approval_expires, approval_cond) = match approval_eval {
            ApprovalEvaluation::Valid {
                source,
                expires_at,
                condition,
                ..
            } => (source, expires_at, condition),
            ApprovalEvaluation::Denied { reason, detail } => {
                return Ok(SendOutcome::BlockedByGuard {
                    release_id: rec.id,
                    guard: "guard_1_approval".to_string(),
                    reason: format!("{reason}: {detail}"),
                    decision: Some(decision),
                });
            }
        };

        // Guard 7: never repeat an unchanged tree whose chance is below threshold.
        if prior_runs > 0 && decision.recommendation != Recommendation::Release {
            return Ok(SendOutcome::BlockedByGuard {
                release_id: rec.id,
                guard: "guard_7_no_low_repeat".to_string(),
                reason: format!(
                    "repeat of unchanged tree '{}' refused: P_now={:.4} ({})",
                    rec.tree,
                    decision.p_now,
                    decision.recommendation.as_str()
                ),
                decision: Some(decision),
            });
        }

        // Guard 2: D39 release rule MUST recommend this tree NOW.
        if decision.recommendation != Recommendation::Release {
            return Ok(SendOutcome::BlockedByGuard {
                release_id: rec.id,
                guard: "guard_2_release_rule".to_string(),
                reason: decision.reason.clone(),
                decision: Some(decision),
            });
        }

        // Guard 5 (second check): enforce REAL pacing against `now` before calling `submit`.
        // Never fabricate a future `submit_at` timestamp without waiting!
        if let Err(reason) = self.can_call_official(now, 1) {
            if read_was_fresh_this_call && self.config.min_seconds_between_calls > 0 {
                self.pending_paced_read = Some(PendingPacedRead {
                    release_id: rec.id.clone(),
                    read_at: now,
                    live,
                    bar_ev_seq,
                });
            }
            return Ok(SendOutcome::BlockedByGuard {
                release_id: rec.id,
                guard: "guard_5_call_rate".to_string(),
                reason: format!("pacing wait required before submit: {reason}"),
                decision: Some(decision),
            });
        }

        // State-machine invariant (`08-privacy-and-release.md` §10): if a `staged`
        // release is approved via the enabled standing rule, record `staged -> approved`
        // before transitioning to `sent`.
        if rec.state == ReleaseState::Staged && approval_source == ApprovalSource::StandingRule {
            ledger.append(
                "release.changed",
                "release",
                json!({
                    "id": rec.id,
                    "tree": rec.tree,
                    "state": "approved",
                    "chance": decision.p_now,
                    "approval": {
                        "tree": rec.tree,
                        "expires": approval_expires.to_rfc3339(),
                        "condition": approval_cond,
                        "source": "standing_rule",
                        "revoked": false,
                    },
                }),
            )?;
        }

        // ------------------------------------------------------------------
        // WRITE-AHEAD PERSISTENCE: transition to `sent` BEFORE calling submit!
        // If `kill -9` hits here or during submit, recovery transitions
        // `sent -> unknown` and searches the public list before any retry.
        // ------------------------------------------------------------------
        ledger.append(
            "release.changed",
            "release",
            json!({
                "id": rec.id,
                "tree": rec.tree,
                "state": "sent",
                "chance": decision.p_now,
                "called_at": now.to_rfc3339(),
            }),
        )?;

        if crash_point == Some(CrashPoint::AfterSentBeforeSubmit) {
            return Ok(SendOutcome::SimulatedCrash {
                release_id: rec.id,
                point: "after_sent_before_submit".to_string(),
            });
        }

        // Single submission call at real `now`. Never retries internally.
        let submit_resp = backend.submit(staged_tree_dir, notes_path, now)?;
        self.note_backend_call(now);

        if crash_point == Some(CrashPoint::AfterSubmitBeforeReplyPersist) {
            return Ok(SendOutcome::SimulatedCrash {
                release_id: rec.id,
                point: "after_submit_before_reply_persist".to_string(),
            });
        }

        match submit_resp {
            OfficialSubmitResponse::Accepted { id } => {
                ledger.append(
                    "release.changed",
                    "release",
                    json!({
                        "id": rec.id,
                        "tree": rec.tree,
                        "state": "accepted",
                        "chance": decision.p_now,
                        "official_id": id,
                    }),
                )?;
                Ok(SendOutcome::Accepted {
                    release_id: rec.id,
                    official_id: id,
                    decision,
                })
            }
            OfficialSubmitResponse::Refused { reason } => {
                ledger.append(
                    "release.changed",
                    "release",
                    json!({
                        "id": rec.id,
                        "tree": rec.tree,
                        "state": "refused",
                        "chance": decision.p_now,
                        "reason": reason,
                    }),
                )?;
                ledger.append(
                    "alert.sent",
                    "release",
                    json!({
                        "code": "release_refused",
                        "release": rec.id,
                        "reason": reason,
                    }),
                )?;
                Ok(SendOutcome::RefusedByOfficial {
                    release_id: rec.id,
                    reason,
                    decision,
                })
            }
            OfficialSubmitResponse::Unknown => {
                ledger.append(
                    "release.changed",
                    "release",
                    json!({
                        "id": rec.id,
                        "tree": rec.tree,
                        "state": "unknown",
                        "chance": decision.p_now,
                        "reason": "lost_or_unreadable_reply",
                    }),
                )?;
                persist_unknown_state(ledger, &rec.id, now, 0, 0, false)?;
                ledger.append(
                    "alert.sent",
                    "release",
                    json!({
                        "code": "release_unknown",
                        "release": rec.id,
                    }),
                )?;
                Ok(SendOutcome::UnknownReply {
                    release_id: rec.id,
                    decision,
                })
            }
        }
    }

    /// Resolves a release in state `unknown` (or a crash-recovered `sent` release)
    /// by searching the live public list for `tree_hash` BEFORE any retry (Spec 08 §10, M3-T04a).
    ///
    /// NEVER calls `official submit`.
    pub fn resolve_unknown<B: OfficialBackend>(
        &mut self,
        ledger: &mut Ledger,
        backend: &mut B,
        release_id: &str,
        polls_completed_so_far: usize,
        now: DateTime<Utc>,
    ) -> Result<UnknownResolution> {
        self.ensure_hydrated(ledger)?;

        let rec = load_release(ledger, release_id)?.ok_or_else(|| {
            ReleaseError::InvalidInput(format!("release '{release_id}' not found"))
        })?;

        if rec.state == ReleaseState::Sent {
            // Crash occurred between write-ahead `sent` and reply persistence:
            // move to `unknown` first and search public list (never resend!).
            ledger.append(
                "release.changed",
                "release",
                json!({
                    "id": rec.id,
                    "tree": rec.tree,
                    "state": "unknown",
                    "reason": "recovered_sent_without_reply",
                }),
            )?;
            persist_unknown_state(ledger, &rec.id, now, 0, 0, false)?;
        } else if rec.state != ReleaseState::Unknown {
            return Err(ReleaseError::InvalidTransition {
                from: rec.state.as_str().to_string(),
                to: "accepted".to_string(),
                detail: "resolve_unknown applies only to 'unknown' or crash-recovered 'sent'"
                    .to_string(),
            });
        }

        let persisted = match load_unknown_state(ledger, &rec.id)? {
            Some(st) if !st.resolved => st,
            _ => {
                persist_unknown_state(ledger, &rec.id, now, 0, 0, false)?;
                PersistedUnknownState {
                    unknown_since: now,
                    polls_completed: 0,
                    max_queue_seen: 0,
                    resolved: false,
                }
            }
        };

        if self.can_call_official(now, 1).is_err() {
            return Ok(UnknownResolution::RateLimited { release_id: rec.id });
        }

        let live = backend.read(now)?;
        self.note_backend_call(now);
        ledger.append(
            "bar.read",
            "release",
            json!({
                "bar": live.bar,
                "step": live.step,
                "in_flight": live.in_flight,
                "called_at": now.to_rfc3339(),
            }),
        )?;

        // Search public list for our tree hash (preferring `ours == true` and not yet bound to another accepted release).
        let already_claimed_ids = claimed_official_ids(ledger)?;
        if let Some(found) = live
            .items
            .iter()
            .find(|it| it.tree == rec.tree && it.ours && !already_claimed_ids.contains(&it.id))
        {
            ledger.append(
                "release.changed",
                "release",
                json!({
                    "id": rec.id,
                    "tree": rec.tree,
                    "state": "accepted",
                    "official_id": found.id,
                    "reason": "found_in_public_list_after_unknown",
                }),
            )?;
            persist_unknown_state(
                ledger,
                &rec.id,
                persisted.unknown_since,
                persisted.polls_completed.max(polls_completed_so_far) + 1,
                persisted.max_queue_seen.max(live.queue as usize),
                true,
            )?;
            return Ok(UnknownResolution::FoundAccepted {
                release_id: rec.id,
                official_id: found.id.clone(),
            });
        }

        let polls = persisted.polls_completed.max(polls_completed_so_far) + 1;
        let effective_queue = persisted.max_queue_seen.max(live.queue as usize);
        let required_polls = effective_queue.max(MIN_UNKNOWN_SEARCH_POLLS);
        let required_duration_s =
            (effective_queue.max(1) as i64) * UNKNOWN_QUEUE_TURNOVER_SECS_PER_ITEM;
        let elapsed_s = (now - persisted.unknown_since).num_seconds();

        persist_unknown_state(
            ledger,
            &rec.id,
            persisted.unknown_since,
            polls,
            effective_queue,
            false,
        )?;

        if polls < required_polls || elapsed_s < required_duration_s {
            return Ok(UnknownResolution::StillSearching {
                release_id: rec.id,
                polls_completed: polls,
                queue_length: effective_queue,
            });
        }

        // Not found after observing a full queue-turnover duration and poll threshold:
        // return to `approved` if approval is still live, else `staged`, with an alert.
        let target_state = match crate::approval::load_release_approval(ledger, release_id)? {
            Some(app) if !app.revoked && app.tree == rec.tree && now < app.expires_at => {
                ReleaseState::Approved
            }
            _ => ReleaseState::Staged,
        };

        ledger.append(
            "release.changed",
            "release",
            json!({
                "id": rec.id,
                "tree": rec.tree,
                "state": target_state.as_str(),
                "reason": "unknown_not_found_after_search",
            }),
        )?;
        persist_unknown_state(
            ledger,
            &rec.id,
            persisted.unknown_since,
            polls,
            effective_queue,
            true,
        )?;
        ledger.append(
            "alert.sent",
            "release",
            json!({
                "code": "release_unknown",
                "release": rec.id,
                "detail": "tree hash not found after search period",
            }),
        )?;

        Ok(UnknownResolution::NotFoundReturnedTo {
            release_id: rec.id,
            state: target_state,
        })
    }

    /// Reconciles all in-progress releases on startup after a crash (`kill -9` / restart).
    ///
    /// Guarantees that a crash in ANY state (`staged`, `approved`, `sent`, `unknown`,
    /// `accepted`, `refused`) NEVER leads to a second submission!
    pub fn recover_after_crash<B: OfficialBackend>(
        &mut self,
        ledger: &mut Ledger,
        backend: &mut B,
        now: DateTime<Utc>,
    ) -> Result<Vec<UnknownResolution>> {
        self.ensure_hydrated(ledger)?;
        let rows: Vec<(String, String)> = {
            let mut stmt = ledger
                .connection()
                .prepare("SELECT id, state FROM release ORDER BY id ASC")?;
            let collected = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            collected
        };

        let mut resolutions = Vec::new();
        for (id, state) in rows {
            match state.as_str() {
                "sent" | "unknown" => {
                    let res = self.resolve_unknown(ledger, backend, &id, 0, now)?;
                    resolutions.push(res);
                }
                "approved" => {
                    let _ = expire_release_if_needed(ledger, &id, now)?;
                }
                _ => {}
            }
        }
        Ok(resolutions)
    }
}

fn persist_unknown_state(
    ledger: &mut Ledger,
    release_id: &str,
    unknown_since: DateTime<Utc>,
    polls_completed: usize,
    max_queue_seen: usize,
    resolved: bool,
) -> Result<()> {
    let key = format!("{RELEASE_UNKNOWN_STATE_PREFIX}{release_id}");
    ledger.append(
        "control.changed",
        "release",
        json!({
            "control": key,
            "release_id": release_id,
            "unknown_since": unknown_since.to_rfc3339(),
            "polls_completed": polls_completed as u64,
            "max_queue_seen": max_queue_seen as u64,
            "resolved": resolved,
        }),
    )?;
    Ok(())
}

fn load_unknown_state(ledger: &Ledger, release_id: &str) -> Result<Option<PersistedUnknownState>> {
    let key = format!("{RELEASE_UNKNOWN_STATE_PREFIX}{release_id}");
    let Some(val) = ledger.get_state(&key)? else {
        return Ok(None);
    };
    let Some(since_str) = val.get("unknown_since").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Ok(unknown_since) = DateTime::parse_from_rfc3339(since_str) else {
        return Ok(None);
    };
    let polls_completed = val
        .get("polls_completed")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let max_queue_seen = val
        .get("max_queue_seen")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let resolved = val
        .get("resolved")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(Some(PersistedUnknownState {
        unknown_since: unknown_since.with_timezone(&Utc),
        polls_completed,
        max_queue_seen,
        resolved,
    }))
}

fn is_evaluator_frozen(ledger: &Ledger, evaluator_id: &str) -> Result<bool> {
    let key = format!("freeze:{evaluator_id}");
    Ok(ledger
        .get_state(&key)?
        .and_then(|v| v.get("frozen").and_then(Value::as_bool))
        .unwrap_or(false))
}

fn claimed_official_ids(ledger: &Ledger) -> Result<BTreeSet<String>> {
    let mut stmt = ledger
        .connection()
        .prepare("SELECT official_id FROM release WHERE official_id IS NOT NULL")?;
    let ids = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    Ok(ids)
}

fn live_items_to_observations(items: &[OfficialListItem]) -> Vec<OfficialRunObservation> {
    items
        .iter()
        .filter_map(|it| {
            let filed_at = DateTime::parse_from_rfc3339(&it.filed_at)
                .ok()?
                .with_timezone(&Utc);
            let scored_at = it
                .scored_at
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc));
            Some(OfficialRunObservation {
                item_id: it.id.clone(),
                tree: it.tree.clone(),
                filed_at,
                scored_at,
                score: it.score,
                ours: it.ours,
                conditions: it.conditions.clone(),
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Post-release handling & Immediate Redraw (M3-08, Spec 08 §9 & §10)
// ---------------------------------------------------------------------------

/// Observed rival copy of a released piece (`public.copied`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyObservation {
    pub piece_id: String,
    pub public_item_id: String,
    pub first_seen: String,
    pub minutes: u64,
    pub scored: bool,
}

/// Summary of post-release bookkeeping actions performed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostReleaseSummary {
    pub release_id: String,
    pub lowered_to_open: Vec<String>,
    pub kept_private_d35: Vec<String>,
    pub pieces_marked_released: Vec<String>,
    pub prediction_event_seq: u64,
    pub copies_logged: usize,
}

/// Executes post-release updates (`docs/spec/08-privacy-and-release.md` §10, M3-08):
/// - Marks every eligible record in `report.becomes_open` as `open` (`class.lowered` by `release`).
/// - Refuses to lower prices, closures (dead ends), or `measured` claims (keeps them `private`, D35!).
/// - Marks pieces in `released_piece_ids` as state `released`.
/// - Logs prediction vs official result (`prediction.recorded`) and observed copies (`public.copied`).
/// - Stores the official `result` on the `release` record.
#[allow(clippy::too_many_arguments)]
pub fn finalize_post_release(
    ledger: &mut Ledger,
    release_id: &str,
    report: &ExportReport,
    released_piece_ids: &[String],
    official_result: &OfficialWaitResponse,
    copies: &[CopyObservation],
    lineage: &str,
    evaluator_id: &str,
    predicted_mean: f64,
    prediction_error: f64,
    calibration_id: Option<&str>,
) -> Result<PostReleaseSummary> {
    let rec = load_release(ledger, release_id)?
        .ok_or_else(|| ReleaseError::InvalidInput(format!("release '{release_id}' not found")))?;

    if rec.state != ReleaseState::Accepted {
        return Err(ReleaseError::InvalidTransition {
            from: rec.state.as_str().to_string(),
            to: "finalized".to_string(),
            detail: format!(
                "finalize_post_release requires release '{release_id}' to be in state 'accepted', found '{}'",
                rec.state.as_str()
            ),
        });
    }

    let official_mean = official_result.score.ok_or_else(|| {
        ReleaseError::InvalidInput(format!(
            "finalize_post_release requires a scored official result (score is None for official_id '{}', state '{}')",
            official_result.id, official_result.state
        ))
    })?;
    if !official_mean.is_finite() {
        return Err(ReleaseError::InvalidInput(format!(
            "official score must be finite, got {official_mean}"
        )));
    }

    // Store official result on the release record.
    ledger.append(
        "release.changed",
        "release",
        json!({
            "id": rec.id,
            "tree": rec.tree,
            "state": "accepted",
            "official_id": official_result.id,
            "result": {
                "score": official_result.score,
                "promoted": official_result.promoted,
                "state": official_result.state,
                "conditions": official_result.conditions,
            },
        }),
    )?;

    // Lower only what was shown (`becomes_open`), NEVER prices, closures, or measured claims (D35).
    let mut lowered_to_open = Vec::new();
    let mut kept_private_d35 = Vec::new();
    for record_id in &report.becomes_open {
        let is_protected_claim = ledger
            .connection()
            .query_row(
                "SELECT kind, origin, class FROM claim WHERE id = ?1",
                [record_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;

        if let Some((kind, origin, cls)) = is_protected_claim {
            if origin == "measured" || matches!(kind.as_str(), "price" | "closure") {
                kept_private_d35.push(record_id.clone());
                continue;
            }
            if cls != "open" {
                ledger.append(
                    "class.lowered",
                    "release",
                    json!({
                        "record": record_id,
                        "from": cls,
                        "to": "open",
                        "reason": format!("published in approved release {release_id}"),
                    }),
                )?;
                lowered_to_open.push(record_id.clone());
            }
            continue;
        }

        // Check piece / question / base tables.
        if let Some(cls) = lookup_non_claim_class(ledger, record_id)? {
            if cls != "open" {
                ledger.append(
                    "class.lowered",
                    "release",
                    json!({
                        "record": record_id,
                        "from": cls,
                        "to": "open",
                        "reason": format!("published in approved release {release_id}"),
                    }),
                )?;
                lowered_to_open.push(record_id.clone());
            }
        }
    }

    // Mark pieces in this tree as `released`.
    let mut pieces_marked_released = Vec::new();
    for pid in released_piece_ids {
        ledger.append(
            "piece.changed",
            "release",
            json!({
                "id": pid,
                "state": "released",
            }),
        )?;
        pieces_marked_released.push(pid.clone());
    }

    // Log official result into the running prediction table.
    let prediction_event_seq = record_prediction_result(
        ledger,
        "release",
        &rec.tree,
        lineage,
        evaluator_id,
        predicted_mean,
        prediction_error,
        calibration_id,
        Some(release_id),
        official_mean,
        1,
        serde_json::to_value(&official_result.conditions)?,
    )?;

    // Log observed copies.
    for cp in copies {
        ledger.append(
            "public.copied",
            "watcher",
            json!({
                "piece": cp.piece_id,
                "item": cp.public_item_id,
                "first_seen": cp.first_seen,
                "minutes": cp.minutes,
            }),
        )?;
    }

    Ok(PostReleaseSummary {
        release_id: release_id.to_string(),
        lowered_to_open,
        kept_private_d35,
        pieces_marked_released,
        prediction_event_seq,
        copies_logged: copies.len(),
    })
}

fn lookup_non_claim_class(ledger: &Ledger, record_id: &str) -> Result<Option<String>> {
    for table in ["piece", "question", "base"] {
        let sql = format!("SELECT class FROM {table} WHERE id = ?1");
        let cls: Option<String> = ledger
            .connection()
            .query_row(&sql, [record_id], |r| r.get(0))
            .optional()?;
        if cls.is_some() {
            return Ok(cls);
        }
    }
    Ok(None)
}

/// Decision for immediate redraw while no rival copy has been scored (Spec 08 §9 & §10, M3-08).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RedrawDecision {
    RedrawNow,
    Skip { reason: String },
}

/// Checks whether a released tree should be redrawn immediately (as soon as the
/// first run is no longer in flight, while no rival copy has been scored, and within
/// exclusive-run and rule guards).
pub fn evaluate_immediate_redraw(
    live: &OfficialReadResponse,
    copies: &[CopyObservation],
    our_runs_for_tree: usize,
    exclusive_runs_allowed: usize,
    max_in_flight: u32,
    rule_recommends: bool,
) -> RedrawDecision {
    if copies.iter().any(|c| c.scored) {
        return RedrawDecision::Skip {
            reason: "a rival copy has already been scored".to_string(),
        };
    }
    if our_runs_for_tree >= exclusive_runs_allowed {
        return RedrawDecision::Skip {
            reason: format!(
                "exclusive run limit reached ({our_runs_for_tree}/{exclusive_runs_allowed})"
            ),
        };
    }
    if live.in_flight >= max_in_flight {
        return RedrawDecision::Skip {
            reason: format!(
                "wait for in-flight run to finish (in_flight={}, max={})",
                live.in_flight, max_in_flight
            ),
        };
    }
    if !rule_recommends {
        return RedrawDecision::Skip {
            reason: "release rule does not recommend a redraw now".to_string(),
        };
    }
    RedrawDecision::RedrawNow
}

// ---------------------------------------------------------------------------
// Bar-moved handler (M3-08, Spec 08 §10, D17)
// ---------------------------------------------------------------------------

/// One confirmed piece in our private stack for bar-moved reporting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfirmedStackEntry {
    pub piece_id: String,
    pub value: f64,
    pub base: String,
}

/// One open pool with its measured size for bar-moved reporting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenPool {
    pub name: String,
    pub measured_size: f64,
    pub stale: bool,
}

/// Report emitted when the official bar or step moves (Spec 08 §10, D17, M3-08).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BarMovedReport {
    pub old_pass_mark: f64,
    pub new_pass_mark: f64,
    pub champion_m: f64,
    /// Remaining positive distance from champion predicted mean to new pass mark.
    pub distance: f64,
    pub confirmed_stack: Vec<ConfirmedStackEntry>,
    pub open_pools_by_size: Vec<OpenPool>,
    pub open_pools_sum: f64,
    /// True when `open_pools_sum < distance`.
    pub pools_insufficient: bool,
    /// Largest open pool lane signaled to switch to a structural rewrite when pools cannot cover distance (D17).
    pub switch_largest_pool_lane_to_structural_rewrite: Option<String>,
    pub summary: String,
}

/// Handles a moved bar or promotion step (`docs/spec/08-privacy-and-release.md` §10, D17):
/// computes distance, confirmed stack, open pools sorted by size, states plainly if
/// open pools sum < distance, and signals the largest-pool lane to switch to structural rewrite.
#[allow(clippy::too_many_arguments)]
pub fn handle_bar_moved(
    ledger: Option<&mut Ledger>,
    old_bar: f64,
    old_step: f64,
    new_bar: f64,
    new_step: f64,
    champion_m: f64,
    confirmed_stack: &[ConfirmedStackEntry],
    open_pools: &[OpenPool],
) -> Result<BarMovedReport> {
    let old_pass_mark = old_bar + old_step;
    let new_pass_mark = new_bar + new_step;
    let distance = (new_pass_mark - champion_m).max(0.0);

    let mut pools_sorted = open_pools.to_vec();
    pools_sorted.sort_by(|a, b| {
        b.measured_size
            .total_cmp(&a.measured_size)
            .then_with(|| a.name.cmp(&b.name))
    });

    let open_pools_sum: f64 = pools_sorted.iter().map(|p| p.measured_size.max(0.0)).sum();
    let pools_insufficient = open_pools_sum < distance;
    let switch_lane = if pools_insufficient {
        pools_sorted.first().map(|p| p.name.clone())
    } else {
        None
    };

    let mut summary = format!(
        "Bar moved: pass mark {:.2} -> {:.2}. Distance from champion ({:.2}) to new pass mark: {:.2} units.\n",
        old_pass_mark, new_pass_mark, champion_m, distance
    );
    summary.push_str(&format!(
        "Confirmed stack ({} piece(s)): {}\n",
        confirmed_stack.len(),
        confirmed_stack
            .iter()
            .map(|p| format!("{} (+{:.2} on {})", p.piece_id, p.value, p.base))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    summary.push_str("Open pools by size:\n");
    for p in &pools_sorted {
        summary.push_str(&format!(
            "  - {}: {:.2} units{}\n",
            p.name,
            p.measured_size,
            if p.stale { " (stale)" } else { "" }
        ));
    }
    if pools_insufficient {
        summary.push_str(&format!(
            "PLAIN STATEMENT: Open pools sum ({:.2} units) is less than distance to bar ({:.2} units). ",
            open_pools_sum, distance
        ));
        if let Some(ref lane) = switch_lane {
            summary.push_str(&format!(
                "Signaling largest-pool lane '{}' to switch to structural rewrite (D17).\n",
                lane
            ));
        } else {
            summary.push_str("No open pools remain; structural rewrite required (D17).\n");
        }
    }

    if let Some(l) = ledger {
        // Spec 09 §6.1: alert channels receive only public facts (never private `distance`
        // derived from our champion measurement or private pool names).
        l.append(
            "alert.sent",
            "release",
            json!({
                "code": "bar_moved",
                "old_pass_mark": old_pass_mark,
                "new_pass_mark": new_pass_mark,
                "pools_insufficient": pools_insufficient,
            }),
        )?;
    }

    Ok(BarMovedReport {
        old_pass_mark,
        new_pass_mark,
        champion_m,
        distance,
        confirmed_stack: confirmed_stack.to_vec(),
        open_pools_by_size: pools_sorted,
        open_pools_sum,
        pools_insufficient,
        switch_largest_pool_lane_to_structural_rewrite: switch_lane,
        summary,
    })
}

// ---------------------------------------------------------------------------
// Public History Replay Player (M3-07, M3-T02)
// ---------------------------------------------------------------------------

/// One chronological step in a public-history replay (M3-07 / M3-T02).
#[derive(Debug, Clone)]
pub struct ReplayEvent {
    pub at: DateTime<Utc>,
    pub label: String,
    pub action: ReplayAction,
}

/// Action performed at a replay timestamp (controller sees ONLY what was known at `at`).
#[derive(Debug, Clone)]
pub enum ReplayAction {
    /// Update bar/step or inject newly visible public items at `at`.
    PublicUpdate {
        bar: Option<f64>,
        step: Option<f64>,
        new_items: Vec<OfficialListItem>,
    },
    /// Attempt to send a release using the controller at `at`.
    AttemptSend {
        release_id: String,
        staged_tree_dir: PathBuf,
        notes_path: PathBuf,
        rule_input: ReleaseRuleInput,
        exclusive_runs_allowed: usize,
    },
    /// Fire a burst of `count` rapid send attempts separated by `spacing_secs`.
    BurstSend {
        count: usize,
        spacing_secs: u64,
        release_id: String,
        staged_tree_dir: PathBuf,
        notes_path: PathBuf,
        rule_input: ReleaseRuleInput,
        exclusive_runs_allowed: usize,
    },
}

/// Recorded outcome of one replay step, including the three D39 numbers when computed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayStepOutcome {
    pub at: DateTime<Utc>,
    pub label: String,
    pub p_now: Option<f64>,
    pub h: Option<f64>,
    pub p_later: Option<f64>,
    pub recommendation: Option<Recommendation>,
    pub outcome: String,
    pub sent_to_server: bool,
}

/// Aggregate result of running [`ReplayPlayer::run`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayReport {
    pub steps: Vec<ReplayStepOutcome>,
    pub total_server_calls: usize,
    pub total_submissions: usize,
    pub max_calls_in_window: usize,
}

impl ReplayReport {
    /// Prints every recommendation with its three numbers (`P_now`, `h`, `P_later`) (M3-07).
    pub fn format_summary(&self) -> String {
        let mut out = format!(
            "History replay: {} step(s), server_calls={}, submissions={}\n",
            self.steps.len(),
            self.total_server_calls,
            self.total_submissions
        );
        for s in &self.steps {
            match (s.p_now, s.h, s.p_later, s.recommendation) {
                (Some(pn), Some(h), Some(pl), Some(rec)) => {
                    out.push_str(&format!(
                        "  [{}] {}: P_now={:.3} h={:.3} P_later={:.3} rec={} outcome={} sent={}\n",
                        s.at.to_rfc3339(),
                        s.label,
                        pn,
                        h,
                        pl,
                        rec.as_str(),
                        s.outcome,
                        s.sent_to_server
                    ));
                }
                _ => {
                    out.push_str(&format!(
                        "  [{}] {}: outcome={} sent={}\n",
                        s.at.to_rfc3339(),
                        s.label,
                        s.outcome,
                        s.sent_to_server
                    ));
                }
            }
        }
        out
    }
}

/// Replays chronological public history events against a [`ReleaseController`] and
/// [`MockOfficialServer`], feeding only what was known at each moment (M3-07 / M3-T02).
pub struct ReplayPlayer;

impl ReplayPlayer {
    pub fn run(
        ledger: &mut Ledger,
        controller: &mut ReleaseController,
        server: &mut MockOfficialServer,
        events: &[ReplayEvent],
        check_window_secs: u64,
    ) -> Result<ReplayReport> {
        // Verify strict chronological ordering so no future information leaks backward.
        for pair in events.windows(2) {
            if pair[1].at < pair[0].at {
                return Err(ReleaseError::InvalidInput(format!(
                    "replay events must be chronologically ordered ({} < {})",
                    pair[1].at.to_rfc3339(),
                    pair[0].at.to_rfc3339()
                )));
            }
        }

        let mut steps = Vec::new();
        for ev in events {
            server.advance(ev.at);
            match &ev.action {
                ReplayAction::PublicUpdate {
                    bar,
                    step,
                    new_items,
                } => {
                    if let Some(b) = bar {
                        server.set_bar(*b);
                    }
                    if let Some(s) = step {
                        server.set_step(*s);
                    }
                    for item in new_items {
                        server.inject_item(item.clone());
                    }
                    steps.push(ReplayStepOutcome {
                        at: ev.at,
                        label: ev.label.clone(),
                        p_now: None,
                        h: None,
                        p_later: None,
                        recommendation: None,
                        outcome: format!("public_update({} items)", new_items.len()),
                        sent_to_server: false,
                    });
                }
                ReplayAction::AttemptSend {
                    release_id,
                    staged_tree_dir,
                    notes_path,
                    rule_input,
                    exclusive_runs_allowed,
                } => {
                    let before_subs = server.stats().submit_calls;
                    let out = controller.try_send(
                        ledger,
                        server,
                        release_id,
                        staged_tree_dir,
                        notes_path,
                        rule_input.clone(),
                        *exclusive_runs_allowed,
                        ev.at,
                        None,
                    )?;
                    let sent = server.stats().submit_calls > before_subs;
                    steps.push(outcome_to_step(ev.at, &ev.label, &out, sent));
                }
                ReplayAction::BurstSend {
                    count,
                    spacing_secs,
                    release_id,
                    staged_tree_dir,
                    notes_path,
                    rule_input,
                    exclusive_runs_allowed,
                } => {
                    for i in 0..*count {
                        let t = ev.at + Duration::seconds((i as u64 * *spacing_secs) as i64);
                        server.advance(t);
                        let before_subs = server.stats().submit_calls;
                        let out = controller.try_send(
                            ledger,
                            server,
                            release_id,
                            staged_tree_dir,
                            notes_path,
                            rule_input.clone(),
                            *exclusive_runs_allowed,
                            t,
                            None,
                        )?;
                        let sent = server.stats().submit_calls > before_subs;
                        steps.push(outcome_to_step(
                            t,
                            &format!("{}#{}", ev.label, i + 1),
                            &out,
                            sent,
                        ));
                    }
                }
            }
        }

        let stats = server.stats();
        Ok(ReplayReport {
            steps,
            total_server_calls: stats.total_calls,
            total_submissions: stats.submit_calls,
            max_calls_in_window: stats.max_calls_in_window(check_window_secs),
        })
    }
}

fn outcome_to_step(
    at: DateTime<Utc>,
    label: &str,
    out: &SendOutcome,
    sent_to_server: bool,
) -> ReplayStepOutcome {
    match out {
        SendOutcome::Accepted {
            official_id,
            decision,
            ..
        } => ReplayStepOutcome {
            at,
            label: label.to_string(),
            p_now: Some(decision.p_now),
            h: Some(decision.h),
            p_later: Some(decision.p_later),
            recommendation: Some(decision.recommendation),
            outcome: format!("accepted({official_id})"),
            sent_to_server,
        },
        SendOutcome::RefusedByOfficial {
            reason, decision, ..
        } => ReplayStepOutcome {
            at,
            label: label.to_string(),
            p_now: Some(decision.p_now),
            h: Some(decision.h),
            p_later: Some(decision.p_later),
            recommendation: Some(decision.recommendation),
            outcome: format!("refused_official({reason})"),
            sent_to_server,
        },
        SendOutcome::UnknownReply { decision, .. } => ReplayStepOutcome {
            at,
            label: label.to_string(),
            p_now: Some(decision.p_now),
            h: Some(decision.h),
            p_later: Some(decision.p_later),
            recommendation: Some(decision.recommendation),
            outcome: "unknown".to_string(),
            sent_to_server,
        },
        SendOutcome::BlockedByGuard {
            guard,
            reason,
            decision,
            ..
        } => ReplayStepOutcome {
            at,
            label: label.to_string(),
            p_now: decision.as_ref().map(|d| d.p_now),
            h: decision.as_ref().map(|d| d.h),
            p_later: decision.as_ref().map(|d| d.p_later),
            recommendation: decision.as_ref().map(|d| d.recommendation),
            outcome: format!("blocked({guard}: {reason})"),
            sent_to_server,
        },
        SendOutcome::SimulatedCrash { point, .. } => ReplayStepOutcome {
            at,
            label: label.to_string(),
            p_now: None,
            h: None,
            p_later: None,
            recommendation: None,
            outcome: format!("crash({point})"),
            sent_to_server,
        },
    }
}
