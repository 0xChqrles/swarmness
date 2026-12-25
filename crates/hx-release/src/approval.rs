//! Per-tree approval bound to one tree hash with expiry and optional condition,
//! standing rule (off by default), withdrawal, live condition evaluation, and
//! strict owner-only enforcement (`docs/spec/08-privacy-and-release.md` §8,
//! `docs/spec/09-owner-controls.md` `hx approve`, D40, M3-04).

use chrono::{DateTime, Utc};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use hx_core::Ledger;

use crate::error::{ReleaseError, Result};

/// Ledger state key for the optional standing approval rule (OFF by default).
pub const STANDING_RULE_STATE_KEY: &str = "standing_release_approval";

/// Condition attached to a tree approval or standing rule (Spec 08 §8).
///
/// In version 1 the only condition is `chance >= <number>`, where `chance` is
/// live `P_now` computed against the live bar and step.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalCondition {
    ChanceAtLeast { threshold: f64 },
}

impl ApprovalCondition {
    /// Parses a condition string such as `"chance >= 0.85"`.
    pub fn parse(expr: &str) -> Result<Self> {
        let trimmed = expr.trim();
        let rest = trimmed
            .strip_prefix("chance")
            .ok_or_else(|| ReleaseError::ApprovalRefused {
                reason: "invalid_condition".to_string(),
                detail: format!(
                    "unsupported condition '{expr}': version 1 supports only 'chance >= <number>'"
                ),
            })?
            .trim();
        let rhs = rest
            .strip_prefix(">=")
            .ok_or_else(|| ReleaseError::ApprovalRefused {
                reason: "invalid_condition".to_string(),
                detail: format!(
                    "unsupported condition '{expr}': expected operator '>=' in 'chance >= <number>'"
                ),
            })?
            .trim();
        let threshold: f64 = rhs.parse().map_err(|_| ReleaseError::ApprovalRefused {
            reason: "invalid_condition".to_string(),
            detail: format!("invalid numeric threshold in condition '{expr}'"),
        })?;
        if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold) {
            return Err(ReleaseError::ApprovalRefused {
                reason: "invalid_condition".to_string(),
                detail: format!(
                    "condition threshold {threshold} must be finite and within [0.0, 1.0]"
                ),
            });
        }
        Ok(Self::ChanceAtLeast { threshold })
    }

    /// Formats the canonical expression string (`"chance >= 0.85"`).
    pub fn to_expr(self) -> String {
        match self {
            Self::ChanceAtLeast { threshold } => format!("chance >= {threshold}"),
        }
    }

    /// Evaluates the condition against the live `P_now` chance.
    pub fn holds(self, live_p_now: f64) -> bool {
        if !live_p_now.is_finite() {
            return false;
        }
        match self {
            Self::ChanceAtLeast { threshold } => live_p_now >= threshold,
        }
    }
}

/// Stored per-tree approval record (`docs/spec/02-data-model.md` §5.8, D40).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeApproval {
    pub tree: String,
    pub expires_at: DateTime<Utc>,
    pub condition: Option<ApprovalCondition>,
    pub revoked: bool,
    pub reason: Option<String>,
}

/// Standing approval rule (D40): exists and is **OFF by default**.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StandingRule {
    pub enabled: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub condition: Option<ApprovalCondition>,
    pub updated_at: Option<String>,
}

impl StandingRule {
    pub fn off() -> Self {
        Self {
            enabled: false,
            expires_at: None,
            condition: None,
            updated_at: None,
        }
    }
}

/// Source of an active approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalSource {
    PerTree,
    StandingRule,
}

/// Outcome of evaluating an approval at send time against live bar/step (`P_now`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ApprovalEvaluation {
    Valid {
        source: ApprovalSource,
        tree: String,
        expires_at: DateTime<Utc>,
        condition: Option<String>,
    },
    Denied {
        reason: String,
        detail: String,
    },
}

impl ApprovalEvaluation {
    pub fn is_valid(&self) -> bool {
        matches!(self, Self::Valid { .. })
    }
}

fn require_owner_actor(by: &str) -> Result<()> {
    if by != "owner" {
        return Err(ReleaseError::ApprovalRefused {
            reason: "owner_only".to_string(),
            detail: format!(
                "only 'owner' may grant, revoke, or configure release approvals (got by='{by}')"
            ),
        });
    }
    Ok(())
}

/// Grants an approval bound strictly to ONE `tree_hash` with a required future expiry
/// and optional condition (`hx approve <tree-hash> --expires <time> [--if "..."]`, D40).
///
/// Refuses if:
/// - `by != "owner"` (a leg or harness component can never write an approval),
/// - `expires_at <= now` (expiry in the past),
/// - no staged release exists for `release_id`,
/// - the release's `tree` does not equal `tree_hash`,
/// - the release's `export_report_hash` is missing,
/// - the release is not in state `staged` or `approved`.
#[allow(clippy::too_many_arguments)]
pub fn approve_tree(
    ledger: &mut Ledger,
    by: &str,
    release_id: &str,
    tree_hash: &str,
    expires_at: DateTime<Utc>,
    condition: Option<ApprovalCondition>,
    now: DateTime<Utc>,
) -> Result<TreeApproval> {
    require_owner_actor(by)?;

    if tree_hash.trim().is_empty() {
        return Err(ReleaseError::ApprovalRefused {
            reason: "invalid_tree_hash".to_string(),
            detail: "tree_hash must not be empty".to_string(),
        });
    }
    if expires_at <= now {
        return Err(ReleaseError::ApprovalRefused {
            reason: "expiry_in_past".to_string(),
            detail: format!(
                "approval expiry {} must be after current time {}",
                expires_at.to_rfc3339(),
                now.to_rfc3339()
            ),
        });
    }

    let row: Option<(String, String, Option<String>)> = ledger
        .connection()
        .query_row(
            "SELECT tree, state, export_report_hash FROM release WHERE id = ?1",
            [release_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    let (stored_tree, state, export_report_hash) =
        row.ok_or_else(|| ReleaseError::ApprovalRefused {
            reason: "no_staged_release".to_string(),
            detail: format!("no staged release found with id '{release_id}'"),
        })?;

    if stored_tree != tree_hash {
        return Err(ReleaseError::ApprovalRefused {
            reason: "tree_hash_mismatch".to_string(),
            detail: format!(
                "release '{release_id}' has tree '{stored_tree}', cannot approve '{tree_hash}'"
            ),
        });
    }
    if export_report_hash
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        return Err(ReleaseError::ApprovalRefused {
            reason: "missing_export_report".to_string(),
            detail: format!("release '{release_id}' has no stored export report"),
        });
    }
    if !matches!(state.as_str(), "staged" | "approved") {
        return Err(ReleaseError::ApprovalRefused {
            reason: "invalid_state".to_string(),
            detail: format!(
                "cannot approve release '{release_id}' in state '{state}' (must be 'staged' or 'approved')"
            ),
        });
    }

    let approval_json = json!({
        "tree": tree_hash,
        "expires": expires_at.to_rfc3339(),
        "condition": condition.map(ApprovalCondition::to_expr),
        "revoked": false,
    });

    ledger.append(
        "release.changed",
        "owner",
        json!({
            "id": release_id,
            "tree": tree_hash,
            "state": "approved",
            "approval": approval_json,
        }),
    )?;

    Ok(TreeApproval {
        tree: tree_hash.to_string(),
        expires_at,
        condition,
        revoked: false,
        reason: None,
    })
}

/// Withdraws an existing approval before sending (`hx approve --revoke <tree-hash>`).
/// Transitions the release from `approved` back to `staged`.
pub fn revoke_approval(
    ledger: &mut Ledger,
    by: &str,
    release_id: &str,
    tree_hash: &str,
    reason: &str,
) -> Result<()> {
    require_owner_actor(by)?;

    let row: Option<(String, String)> = ledger
        .connection()
        .query_row(
            "SELECT tree, state FROM release WHERE id = ?1",
            [release_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let (stored_tree, state) = row.ok_or_else(|| ReleaseError::ApprovalRefused {
        reason: "no_release".to_string(),
        detail: format!("release '{release_id}' not found"),
    })?;

    if stored_tree != tree_hash {
        return Err(ReleaseError::ApprovalRefused {
            reason: "tree_hash_mismatch".to_string(),
            detail: format!("release '{release_id}' has tree '{stored_tree}', not '{tree_hash}'"),
        });
    }
    if state != "approved" {
        return Err(ReleaseError::ApprovalRefused {
            reason: "not_approved".to_string(),
            detail: format!(
                "cannot revoke release '{release_id}' in state '{state}' (only 'approved' can be revoked)"
            ),
        });
    }

    ledger.append(
        "release.changed",
        "owner",
        json!({
            "id": release_id,
            "tree": tree_hash,
            "state": "staged",
            "approval": {
                "tree": tree_hash,
                "revoked": true,
                "reason": reason,
            },
            "reason": format!("revoked: {reason}"),
        }),
    )?;

    Ok(())
}

/// Configures the standing approval rule (`hx approve --standing on|off`, D40).
/// The standing rule is **OFF by default** and always requires an expiry + condition when enabled.
pub fn set_standing_rule(
    ledger: &mut Ledger,
    by: &str,
    enabled: bool,
    expires_at: Option<DateTime<Utc>>,
    condition: Option<ApprovalCondition>,
    now: DateTime<Utc>,
) -> Result<StandingRule> {
    require_owner_actor(by)?;

    if enabled {
        let exp = expires_at.ok_or_else(|| ReleaseError::ApprovalRefused {
            reason: "missing_expiry".to_string(),
            detail: "enabling standing approval rule requires an expiry".to_string(),
        })?;
        if exp <= now {
            return Err(ReleaseError::ApprovalRefused {
                reason: "expiry_in_past".to_string(),
                detail: "standing rule expiry must be in the future".to_string(),
            });
        }
        if condition.is_none() {
            return Err(ReleaseError::ApprovalRefused {
                reason: "missing_condition".to_string(),
                detail: "enabling standing approval rule requires a condition".to_string(),
            });
        }
    }

    let ev = ledger.append(
        "control.changed",
        "owner",
        json!({
            "control": STANDING_RULE_STATE_KEY,
            "enabled": enabled,
            "expires": expires_at.map(|t| t.to_rfc3339()),
            "condition": condition.map(ApprovalCondition::to_expr),
        }),
    )?;

    Ok(StandingRule {
        enabled,
        expires_at,
        condition,
        updated_at: Some(ev.ts),
    })
}

/// Reads the current standing approval rule from the ledger.
/// Defaults to **OFF** (`enabled: false`) when never set (D40).
pub fn current_standing_rule(ledger: &Ledger) -> Result<StandingRule> {
    let Some(val) = ledger.get_state(STANDING_RULE_STATE_KEY)? else {
        return Ok(StandingRule::off());
    };
    let enabled = val.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let expires_at = val
        .get("expires")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));
    let condition = val
        .get("condition")
        .and_then(Value::as_str)
        .map(ApprovalCondition::parse)
        .transpose()?;
    let updated_at: Option<String> = ledger
        .connection()
        .query_row(
            "SELECT since FROM state WHERE key = ?1",
            [STANDING_RULE_STATE_KEY],
            |r| r.get(0),
        )
        .optional()?;
    Ok(StandingRule {
        enabled,
        expires_at,
        condition,
        updated_at,
    })
}

/// Loads the stored approval JSON on a `release` row, if present.
pub fn load_release_approval(ledger: &Ledger, release_id: &str) -> Result<Option<TreeApproval>> {
    let raw: Option<Option<String>> = ledger
        .connection()
        .query_row(
            "SELECT approval FROM release WHERE id = ?1",
            [release_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(Some(json_str)) = raw else {
        return Ok(None);
    };
    let val: Value = serde_json::from_str(&json_str)?;
    let tree = val
        .get("tree")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let revoked = val.get("revoked").and_then(Value::as_bool).unwrap_or(false);
    let reason = val.get("reason").and_then(Value::as_str).map(String::from);
    if revoked {
        return Ok(Some(TreeApproval {
            tree,
            expires_at: DateTime::<Utc>::from_timestamp(0, 0).expect("epoch"),
            condition: None,
            revoked: true,
            reason,
        }));
    }
    let expires_str = val.get("expires").and_then(Value::as_str).ok_or_else(|| {
        ReleaseError::ApprovalRefused {
            reason: "malformed_approval".to_string(),
            detail: format!("release '{release_id}' approval is missing 'expires'"),
        }
    })?;
    let expires_at = DateTime::parse_from_rfc3339(expires_str)
        .map_err(|e| ReleaseError::ApprovalRefused {
            reason: "malformed_approval".to_string(),
            detail: format!("invalid approval expiry '{expires_str}': {e}"),
        })?
        .with_timezone(&Utc);
    let condition = val
        .get("condition")
        .and_then(Value::as_str)
        .map(ApprovalCondition::parse)
        .transpose()?;

    Ok(Some(TreeApproval {
        tree,
        expires_at,
        condition,
        revoked: false,
        reason,
    }))
}

/// If `release_id` is currently `approved` and its per-tree approval has expired
/// (`now >= expires_at`), returns it to `staged` (`docs/spec/08-privacy-and-release.md` §8 & §10).
/// Returns `Ok(true)` if the release was expired and moved back to `staged`.
pub fn expire_release_if_needed(
    ledger: &mut Ledger,
    release_id: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let row: Option<(String, String)> = ledger
        .connection()
        .query_row(
            "SELECT tree, state FROM release WHERE id = ?1",
            [release_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((tree, state)) = row else {
        return Ok(false);
    };
    if state != "approved" {
        return Ok(false);
    }
    let Some(approval) = load_release_approval(ledger, release_id)? else {
        return Ok(false);
    };
    if !approval.revoked && now >= approval.expires_at {
        ledger.append(
            "release.changed",
            "release",
            json!({
                "id": release_id,
                "tree": tree,
                "state": "staged",
                "reason": "approval_expired",
            }),
        )?;
        return Ok(true);
    }
    Ok(false)
}

/// Evaluates whether a valid, live approval exists for `(release_id, tree_hash)` at `now`
/// against the live `P_now` computed from the live bar and step (D40).
///
/// Enforces:
/// - Exclusive-run coverage: an approval covers at most `exclusive_runs_allowed` (1 or 2)
///   runs of this tree, never later repeats.
/// - Exact tree-hash binding: an approval for another tree hash never applies.
/// - Non-revoked and unexpired (`now < expires_at`).
/// - Condition re-evaluated against LIVE `P_now`.
/// - Standing rule only applies if explicitly enabled by owner, unexpired, and condition holds.
pub fn evaluate_approval_live(
    ledger: &Ledger,
    release_id: &str,
    tree_hash: &str,
    live_p_now: f64,
    prior_runs_for_tree: usize,
    exclusive_runs_allowed: usize,
    now: DateTime<Utc>,
) -> Result<ApprovalEvaluation> {
    if prior_runs_for_tree >= exclusive_runs_allowed.max(1) {
        return Ok(ApprovalEvaluation::Denied {
            reason: "exclusive_runs_exhausted".to_string(),
            detail: format!(
                "tree '{tree_hash}' already has {prior_runs_for_tree} official run(s); approval covers only {} exclusive run(s)",
                exclusive_runs_allowed.max(1)
            ),
        });
    }

    if let Some(approval) = load_release_approval(ledger, release_id)? {
        if approval.revoked {
            return Ok(ApprovalEvaluation::Denied {
                reason: "approval_revoked".to_string(),
                detail: format!("approval for release '{release_id}' was revoked"),
            });
        }
        if approval.tree != tree_hash {
            return Ok(ApprovalEvaluation::Denied {
                reason: "tree_hash_mismatch".to_string(),
                detail: format!(
                    "approval is bound to tree '{}', not '{tree_hash}'",
                    approval.tree
                ),
            });
        }
        if now >= approval.expires_at {
            return Ok(ApprovalEvaluation::Denied {
                reason: "approval_expired".to_string(),
                detail: format!(
                    "approval expired at {} (now={})",
                    approval.expires_at.to_rfc3339(),
                    now.to_rfc3339()
                ),
            });
        }
        if let Some(cond) = approval.condition {
            if !cond.holds(live_p_now) {
                return Ok(ApprovalEvaluation::Denied {
                    reason: "condition_false".to_string(),
                    detail: format!(
                        "approval condition '{}' is false for live P_now={:.4}",
                        cond.to_expr(),
                        live_p_now
                    ),
                });
            }
        }
        return Ok(ApprovalEvaluation::Valid {
            source: ApprovalSource::PerTree,
            tree: approval.tree,
            expires_at: approval.expires_at,
            condition: approval.condition.map(ApprovalCondition::to_expr),
        });
    }

    // No per-tree approval on this release: check standing rule (OFF by default).
    let standing = current_standing_rule(ledger)?;
    if standing.enabled {
        let Some(exp) = standing.expires_at else {
            return Ok(ApprovalEvaluation::Denied {
                reason: "standing_rule_invalid".to_string(),
                detail: "standing rule has no expiry".to_string(),
            });
        };
        if now >= exp {
            return Ok(ApprovalEvaluation::Denied {
                reason: "standing_rule_expired".to_string(),
                detail: format!("standing rule expired at {}", exp.to_rfc3339()),
            });
        }
        let Some(cond) = standing.condition else {
            return Ok(ApprovalEvaluation::Denied {
                reason: "standing_rule_invalid".to_string(),
                detail: "standing rule has no condition".to_string(),
            });
        };
        if !cond.holds(live_p_now) {
            return Ok(ApprovalEvaluation::Denied {
                reason: "condition_false".to_string(),
                detail: format!(
                    "standing rule condition '{}' is false for live P_now={:.4}",
                    cond.to_expr(),
                    live_p_now
                ),
            });
        }
        return Ok(ApprovalEvaluation::Valid {
            source: ApprovalSource::StandingRule,
            tree: tree_hash.to_string(),
            expires_at: exp,
            condition: Some(cond.to_expr()),
        });
    }

    Ok(ApprovalEvaluation::Denied {
        reason: "no_approval".to_string(),
        detail: format!("no active approval for release '{release_id}' / tree '{tree_hash}'"),
    })
}
