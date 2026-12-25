//! Held audit vault, lock-time source verification, promotion-only one-word execution,
//! counted uses (`uses_max` / `audit_uses_spent`), and working-vs-audit `divergence` freeze
//! (D47, D56, `docs/spec/11-goals-and-judges.md` §7.1 & §12, M5-10, M5-T12).
//!
//! Privacy invariants:
//! - The audit vault, its cases, owner ratings, and `held_seed` NEVER enter Zone W.
//! - Only `seed_commitment = sha256(held_seed)` and source counts enter `JudgeLock`.
//! - Running the audit at promotion returns strictly [`AuditOutcome::Pass`] or
//!   [`AuditOutcome::Fail`] to Zone W — ZERO numbers, case IDs, or reasons.

use crate::common::{BenchError, Result};
use hx_core::{sha256_hex, to_canonical_json, Ledger, LockedAudit};
use hx_judge::PairChoice;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// Sliding window of recent promotions checked for working-vs-audit divergence (Spec 11 §12).
pub const DIVERGENCE_WINDOW: usize = 5;

/// Number of audit failures within [`DIVERGENCE_WINDOW`] that triggers a `divergence` freeze.
pub const DIVERGENCE_FAILURE_THRESHOLD: usize = 2;

/// Origin source of a held audit case (`11-goals-and-judges.md` §7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditCaseSource {
    /// Owner-supplied cases or held owner-rated pairs (no leg wrote these).
    Owner,
    /// External outcome reading (no leg wrote these).
    Outcome,
    /// Exploit entries discovered by a `break` leg.
    Exploits,
    /// Cases drawn by plan generators using the held seed.
    Generators,
}

impl AuditCaseSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Outcome => "outcome",
            Self::Exploits => "exploits",
            Self::Generators => "generators",
        }
    }

    /// Returns `true` if no leg wrote this source (`owner` or `outcome`).
    pub fn is_outside_non_leg_source(self) -> bool {
        matches!(self, Self::Owner | Self::Outcome)
    }
}

/// Strictly one-word audit result visible to Zone W (Spec 11 §7.1, M5-T12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditOutcome {
    Pass,
    Fail,
}

impl AuditOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
        }
    }
}

/// The ONLY audit payload permitted to reach Zone W: one word (`pass` or `fail`),
/// with ZERO numbers, ZERO case IDs, ZERO reasons, and ZERO canaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditWorkerAnswer {
    pub outcome: AuditOutcome,
}

/// Held owner-rated pair stored in the audit vault (Zone H only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditOwnerPair {
    pub pair_id: String,
    pub item_a_id: String,
    pub item_b_id: String,
    pub item_a_text: String,
    pub item_b_text: String,
    pub owner_choice: PairChoice,
    /// Optional canary marker stored strictly in Zone H (M5-T11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canary: Option<String>,
}

/// Held entry check (from `exploits`, `generators`, `owner`, or `outcome` source).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditEntryCase {
    pub id: String,
    pub source: AuditCaseSource,
    /// Pattern or token that must NOT appear (e.g. an exploit signature or banned house style),
    /// or a required predicate tag evaluated in Zone H.
    pub forbidden_substring: Option<String>,
    pub description: String,
    /// Optional canary string that must never leave Zone H.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canary: Option<String>,
}

/// Zone H audit vault for one judge version (Spec 11 §7.1, M5-10, M5-T12).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditVault {
    pub judge_id: String,
    /// Held secret seed used to draw generator cases; NEVER enters Zone W.
    pub held_seed: String,
    pub uses_max: usize,
    pub agreement_min: f64,
    pub owner_pairs: Vec<AuditOwnerPair>,
    pub entry_cases: Vec<AuditEntryCase>,
}

impl AuditVault {
    pub fn new(
        judge_id: impl Into<String>,
        held_seed: impl Into<String>,
        uses_max: usize,
        agreement_min: f64,
    ) -> Self {
        Self {
            judge_id: judge_id.into(),
            held_seed: held_seed.into(),
            uses_max,
            agreement_min,
            owner_pairs: Vec::new(),
            entry_cases: Vec::new(),
        }
    }

    pub fn add_owner_pair(&mut self, pair: AuditOwnerPair) {
        self.owner_pairs.push(pair);
    }

    pub fn add_entry_case(&mut self, case: AuditEntryCase) {
        self.entry_cases.push(case);
    }

    /// SHA-256 commitment of `held_seed` stored inside `JudgeLock` (Spec 11 §7.2).
    pub fn seed_commitment(&self) -> String {
        sha256_hex(self.held_seed.as_bytes())
    }

    /// Count of held cases grouped by source (`owner`, `outcome`, `exploits`, `generators`).
    pub fn by_source_counts(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        if !self.owner_pairs.is_empty() {
            *counts.entry("owner".to_string()).or_insert(0) += self.owner_pairs.len();
        }
        for c in &self.entry_cases {
            *counts.entry(c.source.as_str().to_string()).or_insert(0) += 1;
        }
        counts
    }

    /// Total number of held audit cases.
    pub fn total_cases(&self) -> usize {
        self.owner_pairs.len() + self.entry_cases.len()
    }

    /// Canonical SHA-256 digest of the audit vault contents (stored in `JudgeLock.audit.hash`).
    pub fn audit_hash(&self) -> Result<String> {
        let val = serde_json::to_value(self)?;
        let canonical = to_canonical_json(&val)?;
        Ok(sha256_hex(canonical.as_bytes()))
    }

    /// Build the [`LockedAudit`] summary embedded in `JudgeLock` (contains counts & hash only,
    /// never the cases themselves).
    pub fn to_locked_audit(&self) -> Result<LockedAudit> {
        Ok(LockedAudit {
            hash: self.audit_hash()?,
            cases: self.total_cases(),
            by_source: self.by_source_counts(),
            uses_max: self.uses_max,
        })
    }

    /// Validates lock preconditions (Spec 11 §7.1, M5-T12):
    /// refuses lock if `has_leg_written_stages` is true and zero active/non-tie cases come from an
    /// outside source that no leg wrote (`owner` or `outcome`).
    pub fn validate_for_lock(&self, has_leg_written_stages: bool) -> Result<()> {
        if self.uses_max == 0 {
            return Err(BenchError::Refused(
                "audit_invalid: audit uses_max must be > 0".to_string(),
            ));
        }
        if has_leg_written_stages {
            let active_owner_pairs = self
                .owner_pairs
                .iter()
                .filter(|p| p.owner_choice != PairChoice::Tie)
                .count();
            let active_outside_entries = self
                .entry_cases
                .iter()
                .filter(|c| match c.source {
                    AuditCaseSource::Owner => c
                        .forbidden_substring
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty()),
                    AuditCaseSource::Outcome => match c.forbidden_substring.as_deref() {
                        Some(s) => !s.trim().is_empty(),
                        None => !c.id.trim().is_empty() && !c.description.trim().is_empty(),
                    },
                    AuditCaseSource::Exploits | AuditCaseSource::Generators => false,
                })
                .count();
            if active_owner_pairs + active_outside_entries == 0 {
                return Err(BenchError::Refused(
                    "audit_no_outside_source: cannot lock judge whose audit has zero active/non-tie cases from an outside source no leg wrote ('owner' or 'outcome')".to_string(),
                ));
            }
        }
        Ok(())
    }
}

/// Inputs provided at promotion time to evaluate the audit in Zone H.
#[derive(Debug, Clone)]
pub struct AuditPromotionInput {
    /// Whether the working part has ALREADY confirmed this stack on fresh jobs.
    /// The audit refuses to run if `false` (Spec 11 §7.1).
    pub working_confirmed: bool,
    /// Full text of the candidate stack items being promoted (checked against entry cases).
    pub stack_item_texts: Vec<String>,
    /// Blind choices made by the promotion graders on the audit's `owner_pairs`
    /// (`pair_id -> PairChoice`). The graders saw ONLY the raw items, never the owner's choice
    /// and never any audit marker (S2).
    pub grader_choices_on_owner_pairs: BTreeMap<String, PairChoice>,
    /// Optional external outcome check passed flag (for `blocks` / world goals).
    pub external_outcome_passed: Option<bool>,
}

/// Result of one promotion audit run (Zone H record + Zone W sanitized one-word answer).
#[derive(Debug, Clone)]
pub struct AuditRunReport {
    /// The ONLY field that may ever be returned to Zone W (`pass` or `fail`).
    pub worker_answer: AuditWorkerAnswer,
    pub uses_after: usize,
    pub uses_max: usize,
    pub divergence_frozen: bool,
    pub filed_issue_id: Option<String>,
    /// Zone H diagnostic counts ONLY — NEVER exposed to workers.
    pub zone_h_owner_agreement: Option<f64>,
    /// Zone H diagnostic ONLY — NEVER exposed to workers.
    pub zone_h_failed_entry_cases: usize,
}

/// Stateful per-judge-version audit counter and divergence monitor (Zone H only).
#[derive(Debug, Clone)]
pub struct AuditController {
    pub vault: AuditVault,
    pub uses: usize,
    pub recent_outcomes: Vec<AuditOutcome>,
    pub divergence_frozen: bool,
}

impl AuditController {
    pub fn new(vault: AuditVault) -> Self {
        Self {
            vault,
            uses: 0,
            recent_outcomes: Vec::new(),
            divergence_frozen: false,
        }
    }

    /// Construct an [`AuditController`] hydrated from persisted Zone H ledger state.
    pub fn open_with_ledger(vault: AuditVault, ledger: &Ledger) -> Result<Self> {
        let mut ctrl = Self::new(vault);
        ctrl.hydrate_from_ledger(ledger)?;
        Ok(ctrl)
    }

    /// Hydrate `uses`, `recent_outcomes`, and `divergence_frozen` from Zone H ledger state so
    /// supervisor restarts can never reset `uses_max` or clear the 2-of-5 `divergence` window.
    pub fn hydrate_from_ledger(&mut self, ledger: &Ledger) -> Result<()> {
        let key = format!("audit_state:{}", self.vault.judge_id);
        if let Some(val) = ledger.get_state(&key)? {
            let persisted_uses = val.get("uses").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            if persisted_uses >= self.uses {
                self.uses = persisted_uses;
                if let Some(arr) = val.get("recent_outcomes").and_then(|v| v.as_array()) {
                    let parsed: Vec<AuditOutcome> = arr
                        .iter()
                        .filter_map(|v| match v.as_str() {
                            Some("pass") => Some(AuditOutcome::Pass),
                            Some("fail") => Some(AuditOutcome::Fail),
                            _ => None,
                        })
                        .collect();
                    self.recent_outcomes = parsed;
                }
                if val
                    .get("divergence_frozen")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                {
                    self.divergence_frozen = true;
                }
            }
        }
        if let Some(freeze_val) =
            ledger.get_state(&format!("freeze:judge:{}", self.vault.judge_id))?
        {
            if freeze_val.get("frozen").and_then(|v| v.as_bool()) == Some(true)
                && freeze_val.get("reason").and_then(|v| v.as_str()) == Some("divergence")
            {
                self.divergence_frozen = true;
            }
        }
        Ok(())
    }

    pub fn remaining_uses(&self) -> usize {
        self.vault.uses_max.saturating_sub(self.uses)
    }

    /// Run the held audit on a stack at promotion time (Spec 11 §7.1 & §12, M5-T12).
    ///
    /// Enforces:
    /// 1. Hydrates persisted uses/outcomes/freeze state from Zone H ledger first.
    /// 2. Refuses if `divergence_frozen` is active.
    /// 3. Only runs on a stack already confirmed by the working part (`working_confirmed == true`).
    /// 4. Refuses once `uses >= uses_max`, emitting an `audit_uses_spent` alert to `ledger`.
    /// 5. Checks held entry cases and held owner-rated pairs (grader agreement >= `agreement_min`).
    /// 6. Tracks the last 5 working-confirmed promotions; if 2 or more fail the audit, appends
    ///    `freeze.changed` (`reason: "divergence"`) and files a judge issue (`claim.added` with
    ///    `kind: "issue"`).
    /// 7. Persists updated uses/outcomes/freeze state into the ledger.
    /// 8. Returns strictly `Pass` or `Fail` in `worker_answer`.
    pub fn run_promotion_audit(
        &mut self,
        ledger: &mut Ledger,
        input: &AuditPromotionInput,
    ) -> Result<AuditRunReport> {
        self.hydrate_from_ledger(ledger)?;

        if self.divergence_frozen {
            return Err(BenchError::Refused(format!(
                "divergence_frozen: judge '{}' is frozen due to working-vs-audit divergence; promotion audits are refused until a new judge version is locked",
                self.vault.judge_id
            )));
        }

        if !input.working_confirmed {
            return Err(BenchError::Refused(
                "audit_requires_working_confirmation: audit runs only at promotion on a stack confirmed by the working part".to_string(),
            ));
        }

        if self.uses >= self.vault.uses_max {
            let _ = ledger.append(
                "alert.sent",
                "bench",
                json!({
                    "code": "audit_uses_spent",
                    "record": self.vault.judge_id,
                    "delivered": true,
                }),
            );
            return Err(BenchError::Refused(format!(
                "audit_uses_spent: audit uses exhausted ({}/{}) for judge '{}'; a new judge version with fresh cases is required",
                self.uses, self.vault.uses_max, self.vault.judge_id
            )));
        }

        self.uses += 1;

        // 1. Evaluate entry cases (exploits / generators / owner entry checks).
        let mut failed_entry_cases = 0usize;
        for case in &self.vault.entry_cases {
            if let Some(ref forbidden) = case.forbidden_substring {
                let needle = forbidden.to_ascii_lowercase();
                if input
                    .stack_item_texts
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains(&needle))
                {
                    failed_entry_cases += 1;
                }
            }
        }

        // 2. Evaluate held owner-rated pairs (check on the promotion graders).
        let mut owner_non_tie = 0usize;
        let mut owner_agreements = 0usize;
        for pair in &self.vault.owner_pairs {
            if pair.owner_choice == PairChoice::Tie {
                continue;
            }
            owner_non_tie += 1;
            if input.grader_choices_on_owner_pairs.get(&pair.pair_id) == Some(&pair.owner_choice) {
                owner_agreements += 1;
            }
        }
        let zone_h_owner_agreement = if owner_non_tie > 0 {
            Some((owner_agreements as f64) / (owner_non_tie as f64))
        } else {
            None
        };
        let owner_pairs_ok = match zone_h_owner_agreement {
            Some(rate) => rate + 1e-12 >= self.vault.agreement_min,
            None => true,
        };

        // 3. External outcome check (for `blocks` / world goals).
        //    When the audit vault carries external `Outcome` cases without a text
        //    `forbidden_substring`, fail closed unless `external_outcome_passed == Some(true)`.
        let has_external_outcome_cases = self
            .vault
            .entry_cases
            .iter()
            .any(|c| c.source == AuditCaseSource::Outcome && c.forbidden_substring.is_none());
        let outcome_ok = if has_external_outcome_cases {
            input.external_outcome_passed == Some(true)
        } else {
            input.external_outcome_passed.unwrap_or(true)
        };

        let outcome = if failed_entry_cases == 0 && owner_pairs_ok && outcome_ok {
            AuditOutcome::Pass
        } else {
            AuditOutcome::Fail
        };

        self.recent_outcomes.push(outcome);

        // 4. Divergence check: 2 failures in the last 5 promotions -> freeze + judge issue.
        let window_start = self.recent_outcomes.len().saturating_sub(DIVERGENCE_WINDOW);
        let recent_failures = self.recent_outcomes[window_start..]
            .iter()
            .filter(|&&o| o == AuditOutcome::Fail)
            .count();

        let mut filed_issue_id = None;
        if recent_failures >= DIVERGENCE_FAILURE_THRESHOLD && !self.divergence_frozen {
            self.divergence_frozen = true;
            ledger.append(
                "freeze.changed",
                "bench",
                json!({
                    "judge": self.vault.judge_id,
                    "frozen": true,
                    "reason": "divergence",
                    "recent_failures": recent_failures,
                    "window": DIVERGENCE_WINDOW,
                }),
            )?;
            let issue_id = ledger.next_id("c")?;
            ledger.append(
                "claim.added",
                "bench",
                json!({
                    "id": issue_id,
                    "kind": "issue",
                    "origin": "derived",
                    "class": "private",
                    "judge": self.vault.judge_id,
                    "stage": "audit",
                    "direction": "over",
                    "statement": "Working part confirmed stacks that failed the held audit in at least 2 of the last 5 promotions.",
                    "evidence": [],
                    "topics": ["judge", "divergence"],
                }),
            )?;
            filed_issue_id = Some(issue_id);
        }

        // Persist updated uses and sliding outcomes to Zone H ledger state (survives restarts).
        let recent_strs: Vec<&str> = self
            .recent_outcomes
            .iter()
            .skip(self.recent_outcomes.len().saturating_sub(DIVERGENCE_WINDOW))
            .map(|o| o.as_str())
            .collect();
        ledger.append(
            "control.changed",
            "bench",
            json!({
                "control": format!("audit_state:{}", self.vault.judge_id),
                "judge": self.vault.judge_id,
                "uses": self.uses,
                "recent_outcomes": recent_strs,
                "divergence_frozen": self.divergence_frozen,
            }),
        )?;

        Ok(AuditRunReport {
            worker_answer: AuditWorkerAnswer { outcome },
            uses_after: self.uses,
            uses_max: self.vault.uses_max,
            divergence_frozen: self.divergence_frozen,
            filed_issue_id,
            zone_h_owner_agreement,
            zone_h_failed_entry_cases: failed_entry_cases,
        })
    }
}
