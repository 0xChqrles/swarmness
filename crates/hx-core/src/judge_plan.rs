//! Measurement plan parsing & validation (Spec 11 §4.3, M5-08, M5-T03),
//! judge lifecycle, `JudgeLock` JSON & SHA-256 verification (Spec 11 §6.1 & §7.2, M5-02, M5-T10),
//! and origin/rung permission matrix enforcement (Spec 11 §8, M5-03, M5-T14).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use hx_judge::RelationState;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::canonical::{is_executable_metadata, sha256_hex, to_canonical_json};
use crate::charter::{validate_charter_for_taste_goal, Charter, DoneRule};
use crate::error::{HxCoreError, Result};
use crate::ledger::{EventRecord, Ledger};

/// Expected average number of jobs per verdict across looks `[2, 4, 8]`
/// (matches Spec 11 §4.2: `per_job = 6` -> `per_verdict_expected = 27 = 6 * 4.5`).
pub const EXPECTED_JOBS_PER_VERDICT: f64 = 4.5;

/// Kind of judge (`11-goals-and-judges.md` §5.1, D45).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JudgeKind {
    Program,
    Pairwise,
    Blocks,
}

impl JudgeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Program => "program",
            Self::Pairwise => "pairwise",
            Self::Blocks => "blocks",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "program" => Ok(Self::Program),
            "pairwise" => Ok(Self::Pairwise),
            "blocks" => Ok(Self::Blocks),
            other => Err(HxCoreError::Epistemic(format!(
                "invalid judge kind '{other}': expected 'program', 'pairwise', or 'blocks'"
            ))),
        }
    }
}

/// Lifecycle state of a judge (`11-goals-and-judges.md` §6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JudgeState {
    Proposed,
    Building,
    Tested,
    Locked,
    Superseded,
    Rejected,
}

impl JudgeState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Building => "building",
            Self::Tested => "tested",
            Self::Locked => "locked",
            Self::Superseded => "superseded",
            Self::Rejected => "rejected",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "proposed" => Ok(Self::Proposed),
            "building" => Ok(Self::Building),
            "tested" => Ok(Self::Tested),
            "locked" => Ok(Self::Locked),
            "superseded" => Ok(Self::Superseded),
            "rejected" => Ok(Self::Rejected),
            other => Err(HxCoreError::Epistemic(format!(
                "invalid judge state '{other}'"
            ))),
        }
    }

    /// Valid transitions from `docs/spec/11-goals-and-judges.md` §6.1.
    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Proposed, Self::Building | Self::Rejected)
                | (
                    Self::Building,
                    Self::Building | Self::Tested | Self::Rejected
                )
                | (Self::Tested, Self::Locked | Self::Building | Self::Rejected)
                | (Self::Locked, Self::Superseded)
        )
    }
}

/// Evidence origin (`11-goals-and-judges.md` §8, D8 & D50).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceOrigin {
    Measured,
    Observed,
    Graded,
    Owner,
    Derived,
    Read,
    Guessed,
}

impl EvidenceOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Measured => "measured",
            Self::Observed => "observed",
            Self::Graded => "graded",
            Self::Owner => "owner",
            Self::Derived => "derived",
            Self::Read => "read",
            Self::Guessed => "guessed",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "measured" => Ok(Self::Measured),
            "observed" => Ok(Self::Observed),
            "graded" => Ok(Self::Graded),
            "owner" => Ok(Self::Owner),
            "derived" => Ok(Self::Derived),
            "read" => Ok(Self::Read),
            "guessed" => Ok(Self::Guessed),
            other => Err(HxCoreError::Epistemic(format!(
                "invalid evidence origin '{other}'"
            ))),
        }
    }
}

/// Metric rung (`11-goals-and-judges.md` §2 & §10.1, D53).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MetricRung {
    Outcome,
    Leading,
    Local,
}

impl MetricRung {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Outcome => "outcome",
            Self::Leading => "leading",
            Self::Local => "local",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "outcome" => Ok(Self::Outcome),
            "leading" => Ok(Self::Leading),
            "local" => Ok(Self::Local),
            other => Err(HxCoreError::Epistemic(format!(
                "invalid metric rung '{other}'"
            ))),
        }
    }
}

/// Stage type (`11-goals-and-judges.md` §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StageType {
    Gate,
    Detector,
    Metric,
    Counter,
    Tripwire,
}

impl StageType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Gate => "gate",
            Self::Detector => "detector",
            Self::Metric => "metric",
            Self::Counter => "counter",
            Self::Tripwire => "tripwire",
        }
    }
}

/// Stage part (`11-goals-and-judges.md` §5.3 & §7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StagePart {
    Working,
    Audit,
}

// ---------------------------------------------------------------------------
// Measurement plan TOML schema & 9-point validation (Spec 11 §4.2–§4.3, M5-T03)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanHeader {
    pub goal: String,
    pub kind: JudgeKind,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanMetric {
    pub id: String,
    pub rung: MetricRung,
    pub origin: EvidenceOrigin,
    #[serde(default)]
    pub delay: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageCost {
    #[serde(default)]
    pub seconds: f64,
    #[serde(default)]
    pub sessions: f64,
    #[serde(default)]
    pub money: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanStage {
    pub id: String,
    #[serde(rename = "type")]
    pub stage_type: StageType,
    pub part: StagePart,
    #[serde(default)]
    pub cmd: Option<String>,
    #[serde(default)]
    pub metric: Option<String>,
    #[serde(default)]
    pub decides: bool,
    pub needs: String,
    #[serde(default)]
    pub cost: StageCost,
    #[serde(default)]
    pub delay_s: Option<u64>,
    #[serde(default)]
    pub max_loss: Option<f64>,
    #[serde(default)]
    pub answers_forbidden: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanDecision {
    pub smallest_gain: f64,
    pub planned_job_error: f64,
    #[serde(default)]
    pub pairs_per_job: Option<usize>,
    #[serde(default)]
    pub slots_per_block: Option<usize>,
    #[serde(default)]
    pub agreement_min: Option<f64>,
    #[serde(default)]
    pub done_rule: Option<DoneRule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanTripwire {
    pub id: String,
    pub stage: String,
    pub max_loss: f64,
    #[serde(default)]
    pub limit: Option<String>,
    #[serde(default)]
    pub answers_forbidden: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanPlanted {
    pub id: String,
    pub made_by: String,
    pub expect: String,
    /// The gate or tripwire that must catch this worse case: `"gate:<id>"` or `"tripwire:<id>"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caught_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanExploit {
    pub id: String,
    pub mechanism: String,
    #[serde(default)]
    pub guard: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanBlindSpot {
    pub id: String,
    pub text: String,
    pub direction: String,
    #[serde(default)]
    pub answers_forbidden: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanAnchors {
    #[serde(default)]
    pub test_pairs: usize,
    #[serde(default)]
    pub fit_pairs: usize,
    #[serde(default)]
    pub retest_pairs: usize,
    #[serde(default)]
    pub audit_pairs: usize,
    #[serde(default)]
    pub pilot_items: usize,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanAudit {
    #[serde(default)]
    pub uses_max: usize,
    #[serde(default)]
    pub sources: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanCostDeclared {
    #[serde(default)]
    pub per_job: StageCost,
    #[serde(default)]
    pub per_verdict_expected: StageCost,
    #[serde(default)]
    pub owner_minutes_setup: f64,
    #[serde(default)]
    pub owner_minutes_per_promotion: f64,
}

/// Full measurement plan TOML (`11-goals-and-judges.md` §4.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasurementPlan {
    pub plan: PlanHeader,
    #[serde(default)]
    pub metric: Vec<PlanMetric>,
    #[serde(default)]
    pub stage: Vec<PlanStage>,
    #[serde(default)]
    pub decision: Option<PlanDecision>,
    #[serde(default)]
    pub tripwire: Vec<PlanTripwire>,
    #[serde(default)]
    pub planted: Vec<PlanPlanted>,
    #[serde(default)]
    pub exploit: Vec<PlanExploit>,
    #[serde(default)]
    pub blind_spot: Vec<PlanBlindSpot>,
    #[serde(default)]
    pub anchors: Option<PlanAnchors>,
    #[serde(default)]
    pub audit: Option<PlanAudit>,
    /// Leg's declared `[cost]` — ignored for budget checking and replaced by program computation.
    #[serde(default)]
    pub cost: Option<PlanCostDeclared>,
    /// Optional explicit mapping from `[forbidden] extra` lines to `"gate:<id>"` / `"tripwire:<id>"` / `"blind_spot:<id>"`.
    #[serde(default)]
    pub forbidden_answers: BTreeMap<String, String>,
}

impl MeasurementPlan {
    /// Reads a plan without checking it.
    pub fn parse(plan_toml: &str) -> Result<Self> {
        toml::from_str(plan_toml)
            .map_err(|e| HxCoreError::Epistemic(format!("plan_invalid: toml parse error: {e}")))
    }
}

/// Program-computed cost derived strictly from the `[[stage]]` list and `[anchors]`
/// (never believing the leg's own `[cost]` totals — Spec 11 §4.3, M5-T03).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComputedPlanCost {
    pub per_job_seconds: f64,
    pub per_job_sessions: f64,
    pub per_job_money: f64,
    pub per_verdict_expected_seconds: f64,
    pub per_verdict_expected_sessions: f64,
    pub per_verdict_expected_money: f64,
    pub expected_evaluator_hours_per_verdict: f64,
    pub owner_minutes_setup: f64,
    pub owner_minutes_per_promotion: f64,
}

/// Output of [`validate_measurement_plan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValidatedPlan {
    pub plan: MeasurementPlan,
    pub computed_cost: ComputedPlanCost,
    pub unresolved_forbidden_blind_spots: Vec<String>,
}

const ALLOWED_STAGE_NEEDS: &[&str] = &[
    "none",
    "toolchain",
    "any_gpu",
    "evaluator",
    "graders",
    "owner",
    "world",
];

/// Validates a `plan.toml` against `charter`, enforcing all 9 requirements of
/// `docs/spec/11-goals-and-judges.md` §4.3 (M5-08, M5-T03).
///
/// Computes costs from the stage list directly (never trusting the leg's `[cost]` table).
pub fn validate_measurement_plan(charter: &Charter, plan_toml: &str) -> Result<ValidatedPlan> {
    let plan = MeasurementPlan::parse(plan_toml)?;

    if plan.plan.goal.trim().is_empty() || plan.plan.summary.trim().is_empty() {
        return Err(HxCoreError::Epistemic(
            "plan_invalid: plan header requires non-empty goal and summary".to_string(),
        ));
    }

    // 1. Outcome metric with its origin.
    let mut metrics_by_id: BTreeMap<&str, &PlanMetric> = BTreeMap::new();
    let mut outcome_metrics: Vec<&PlanMetric> = Vec::new();
    for m in &plan.metric {
        if m.id.trim().is_empty() {
            return Err(HxCoreError::Epistemic(
                "plan_invalid: metric.id must not be empty".to_string(),
            ));
        }
        if metrics_by_id.insert(m.id.as_str(), m).is_some() {
            return Err(HxCoreError::Epistemic(format!(
                "plan_invalid: duplicate metric id '{}'",
                m.id
            )));
        }
        if m.rung == MetricRung::Outcome {
            outcome_metrics.push(m);
        }
    }
    if outcome_metrics.is_empty() {
        return Err(HxCoreError::Epistemic(
            "plan_invalid: outcome_metric: plan must declare at least one metric of rung 'outcome'"
                .to_string(),
        ));
    }
    for om in &outcome_metrics {
        validate_charter_for_taste_goal(charter, om.origin.as_str())
            .map_err(|e| HxCoreError::Epistemic(format!("plan_invalid: taste_of: {e}")))?;
    }

    // 2. Exactly one working stage with `decides = true`; under `program` or `blocks` it must not need `graders`.
    let mut stage_ids: BTreeSet<&str> = BTreeSet::new();
    let mut working_deciding: Vec<&PlanStage> = Vec::new();
    for st in &plan.stage {
        if st.id.trim().is_empty() {
            return Err(HxCoreError::Epistemic(
                "plan_invalid: stage.id must not be empty".to_string(),
            ));
        }
        if !stage_ids.insert(st.id.as_str()) {
            return Err(HxCoreError::Epistemic(format!(
                "plan_invalid: duplicate stage id '{}'",
                st.id
            )));
        }
        if !ALLOWED_STAGE_NEEDS.contains(&st.needs.as_str()) {
            return Err(HxCoreError::Epistemic(format!(
                "plan_invalid: stage '{}' has invalid needs '{}'",
                st.id, st.needs
            )));
        }
        if !st.cost.seconds.is_finite()
            || st.cost.seconds < 0.0
            || !st.cost.sessions.is_finite()
            || st.cost.sessions < 0.0
            || !st.cost.money.is_finite()
            || st.cost.money < 0.0
        {
            return Err(HxCoreError::Epistemic(format!(
                "plan_invalid: stage '{}' has negative or non-finite cost",
                st.id
            )));
        }
        if st.decides {
            if st.part != StagePart::Working || st.stage_type != StageType::Metric {
                return Err(HxCoreError::Epistemic(format!(
                    "plan_invalid: deciding_stage: stage '{}' with decides=true must be part='working' and type='metric'",
                    st.id
                )));
            }
            working_deciding.push(st);
        }
    }
    if working_deciding.len() != 1 {
        return Err(HxCoreError::Epistemic(format!(
            "plan_invalid: deciding_stage: expected exactly 1 working metric stage with decides=true, found {}",
            working_deciding.len()
        )));
    }
    let deciding = working_deciding[0];
    if matches!(plan.plan.kind, JudgeKind::Program | JudgeKind::Blocks)
        && deciding.needs == "graders"
    {
        return Err(HxCoreError::Epistemic(format!(
            "plan_invalid: deciding_stage: kind '{}' deciding stage '{}' must not need 'graders'",
            plan.plan.kind.as_str(),
            deciding.id
        )));
    }

    // 3. `[decision]` table with `done_rule` on a metric of rung `outcome` and origin `measured`/`observed`/`owner` (never `graded`).
    let decision = plan.decision.as_ref().ok_or_else(|| {
        HxCoreError::Epistemic(
            "plan_invalid: decision: missing required [decision] table".to_string(),
        )
    })?;
    if !decision.smallest_gain.is_finite() || decision.smallest_gain <= 0.0 {
        return Err(HxCoreError::Epistemic(
            "plan_invalid: decision.smallest_gain must be finite and > 0".to_string(),
        ));
    }
    if !decision.planned_job_error.is_finite() || decision.planned_job_error < 0.0 {
        return Err(HxCoreError::Epistemic(
            "plan_invalid: decision.planned_job_error must be finite and >= 0".to_string(),
        ));
    }
    let done_rule = decision.done_rule.as_ref().ok_or_else(|| {
        HxCoreError::Epistemic(
            "plan_invalid: decision.done_rule: missing required done_rule".to_string(),
        )
    })?;
    done_rule
        .validate()
        .map_err(|e| HxCoreError::Epistemic(format!("plan_invalid: done_rule: {e}")))?;
    let target_metric = metrics_by_id
        .get(done_rule.metric.as_str())
        .ok_or_else(|| {
            HxCoreError::Epistemic(format!(
                "plan_invalid: done_rule: metric '{}' is not declared in [[metric]]",
                done_rule.metric
            ))
        })?;
    if target_metric.rung != MetricRung::Outcome {
        return Err(HxCoreError::Epistemic(format!(
            "plan_invalid: done_rule: metric '{}' has rung '{}', must be 'outcome'",
            target_metric.id,
            target_metric.rung.as_str()
        )));
    }
    if target_metric.origin == EvidenceOrigin::Graded {
        return Err(HxCoreError::Epistemic(format!(
            "plan_invalid: done_rule: metric '{}' has origin 'graded'; done_rule may never use a graded metric",
            target_metric.id
        )));
    }
    if done_rule.origin != target_metric.origin.as_str() {
        return Err(HxCoreError::Epistemic(format!(
            "plan_invalid: done_rule: origin '{}' does not match metric '{}' origin '{}'",
            done_rule.origin,
            target_metric.id,
            target_metric.origin.as_str()
        )));
    }

    // 4. One tripwire for every `[[limit]]` of the charter.
    let mut seen_tripwire_ids: BTreeSet<&str> = BTreeSet::new();
    for tw in &plan.tripwire {
        if tw.id.trim().is_empty() || tw.stage.trim().is_empty() {
            return Err(HxCoreError::Epistemic(
                "plan_invalid: tripwire: each tripwire requires non-empty id and stage".to_string(),
            ));
        }
        if !seen_tripwire_ids.insert(tw.id.as_str()) {
            return Err(HxCoreError::Epistemic(format!(
                "plan_invalid: tripwire: duplicate tripwire id '{}'",
                tw.id
            )));
        }
        if !stage_ids.contains(tw.stage.as_str()) {
            return Err(HxCoreError::Epistemic(format!(
                "plan_invalid: tripwire '{}': references unknown stage '{}'",
                tw.id, tw.stage
            )));
        }
        if !tw.max_loss.is_finite() || tw.max_loss < 0.0 {
            return Err(HxCoreError::Epistemic(format!(
                "plan_invalid: tripwire '{}': max_loss must be finite and >= 0",
                tw.id
            )));
        }
    }
    if plan.tripwire.len() < charter.limit.len() {
        return Err(HxCoreError::Epistemic(format!(
            "plan_invalid: tripwire: charter defines {} limit(s) but plan defines only {} tripwire(s); each of these needs one: {}",
            charter.limit.len(),
            plan.tripwire.len(),
            charter
                .limit
                .iter()
                .map(|l| l.text.trim())
                .collect::<Vec<_>>()
                .join("; ")
        )));
    }

    // 5. Every line of `[forbidden] extra` must be answered by a gate, tripwire, or declared blind spot.
    let mut unresolved_forbidden_blind_spots = Vec::new();
    for extra in &charter.forbidden.extra {
        let extra_trim = extra.trim();
        if extra_trim.is_empty() {
            continue;
        }
        let extra_lower = extra_trim.to_ascii_lowercase();

        let answered_by_map = plan
            .forbidden_answers
            .iter()
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(extra_trim))
            .map(|(_, v)| v.as_str());

        let answered_by_gate_or_wire = plan.stage.iter().any(|st| {
            matches!(st.stage_type, StageType::Gate | StageType::Tripwire)
                && st
                    .answers_forbidden
                    .as_deref()
                    .is_some_and(|a| a.trim().eq_ignore_ascii_case(extra_trim))
        }) || plan.tripwire.iter().any(|tw| {
            tw.answers_forbidden
                .as_deref()
                .is_some_and(|a| a.trim().eq_ignore_ascii_case(extra_trim))
        });

        let answered_by_blind_spot = plan.blind_spot.iter().find(|bs| {
            bs.answers_forbidden
                .as_deref()
                .is_some_and(|a| a.trim().eq_ignore_ascii_case(extra_trim))
                || bs.text.to_ascii_lowercase().contains(&extra_lower)
        });

        if let Some(target) = answered_by_map {
            if let Some(bs_id) = target.strip_prefix("blind_spot:") {
                if !plan.blind_spot.iter().any(|b| b.id == bs_id) {
                    return Err(HxCoreError::Epistemic(format!(
                        "plan_invalid: forbidden_extra: '{}' references unknown blind_spot '{bs_id}'",
                        extra_trim
                    )));
                }
                unresolved_forbidden_blind_spots.push(extra_trim.to_string());
            } else if let Some(g_id) = target.strip_prefix("gate:") {
                if !plan
                    .stage
                    .iter()
                    .any(|s| s.id == g_id && s.stage_type == StageType::Gate)
                {
                    return Err(HxCoreError::Epistemic(format!(
                        "plan_invalid: forbidden_extra: '{}' references unknown gate '{g_id}'",
                        extra_trim
                    )));
                }
            } else if let Some(tw_id) = target.strip_prefix("tripwire:") {
                if !plan.tripwire.iter().any(|t| t.id == tw_id) {
                    return Err(HxCoreError::Epistemic(format!(
                        "plan_invalid: forbidden_extra: '{}' references unknown tripwire '{tw_id}'",
                        extra_trim
                    )));
                }
            } else {
                return Err(HxCoreError::Epistemic(format!(
                    "plan_invalid: forbidden_extra: '{}' answer '{}' must start with gate:, tripwire:, or blind_spot:",
                    extra_trim, target
                )));
            }
        } else if answered_by_gate_or_wire {
            // Enforced by program gate or tripwire.
        } else if answered_by_blind_spot.is_some() {
            // Declared blind spot: shown to owner at lock and beside every payload to approve.
            unresolved_forbidden_blind_spots.push(extra_trim.to_string());
        } else {
            return Err(HxCoreError::Epistemic(format!(
                "plan_invalid: forbidden_extra: '{}' is not answered by any gate, tripwire, or declared blind_spot",
                extra_trim
            )));
        }
    }

    // 6. At least one planted better case and one planted worse case.
    let has_better = plan.planted.iter().any(|p| p.expect == "better");
    let has_worse = plan.planted.iter().any(|p| p.expect == "worse");
    if !has_better || !has_worse {
        return Err(HxCoreError::Epistemic(format!(
            "plan_invalid: planted: requires at least one planted 'better' case and one 'worse' case (better={has_better}, worse={has_worse})"
        )));
    }
    for p in &plan.planted {
        if p.id.trim().is_empty() || p.made_by.trim().is_empty() {
            return Err(HxCoreError::Epistemic(
                "plan_invalid: planted: each planted case requires non-empty id and made_by"
                    .to_string(),
            ));
        }
        if !matches!(p.expect.as_str(), "better" | "worse") {
            return Err(HxCoreError::Epistemic(format!(
                "plan_invalid: planted '{}': expect must be 'better' or 'worse', got '{}'",
                p.id, p.expect
            )));
        }
    }

    // 7. Exploits list and blind spots list must be present (may declare "none known").
    if plan.exploit.is_empty() {
        return Err(HxCoreError::Epistemic(
            "plan_invalid: exploit: plan must list known exploits (or an entry saying 'none known')"
                .to_string(),
        ));
    }
    if plan.blind_spot.is_empty() {
        return Err(HxCoreError::Epistemic(
            "plan_invalid: blind_spot: plan must list blind spots (or an entry saying 'none known')"
                .to_string(),
        ));
    }
    for bs in &plan.blind_spot {
        if !matches!(bs.direction.as_str(), "under" | "over") {
            return Err(HxCoreError::Epistemic(format!(
                "plan_invalid: blind_spot '{}': direction must be 'under' or 'over', got '{}'",
                bs.id, bs.direction
            )));
        }
    }

    // 8. Audit must have at least one source that no leg writes (`owner` or `outcome`).
    let audit = plan.audit.as_ref().ok_or_else(|| {
        HxCoreError::Epistemic("plan_invalid: audit: missing required [audit] table".to_string())
    })?;
    if audit.uses_max == 0 {
        return Err(HxCoreError::Epistemic(
            "plan_invalid: audit: uses_max must be > 0".to_string(),
        ));
    }
    let has_non_leg_source = audit
        .sources
        .iter()
        .any(|s| matches!(s.as_str(), "owner" | "outcome"));
    if !has_non_leg_source {
        return Err(HxCoreError::Epistemic(
            "plan_invalid: audit: sources must include at least one source no leg writes ('owner' or 'outcome')"
                .to_string(),
        ));
    }

    // 9. Program-computed cost from stage list must fit the charter's budget (leg's own total is NOT believed).
    let computed_cost = compute_plan_cost(&plan);

    if let Some(max_eval_hours) = charter.budget.evaluator_hours {
        if computed_cost.expected_evaluator_hours_per_verdict > max_eval_hours + 1e-9 {
            return Err(HxCoreError::Epistemic(format!(
                "plan_invalid: budget: computed evaluator hours per verdict ({:.3}h) exceeds charter budget ({:.3}h)",
                computed_cost.expected_evaluator_hours_per_verdict, max_eval_hours
            )));
        }
    }
    if computed_cost.per_verdict_expected_money > charter.budget.money + 1e-9 {
        return Err(HxCoreError::Epistemic(format!(
            "plan_invalid: budget: computed money per verdict ({:.2}) exceeds charter budget ({:.2})",
            computed_cost.per_verdict_expected_money, charter.budget.money
        )));
    }
    if let Some(max_owner_min) = charter.budget.owner_minutes_per_week {
        if computed_cost.owner_minutes_per_promotion > max_owner_min + 1e-9 {
            return Err(HxCoreError::Epistemic(format!(
                "plan_invalid: budget: computed owner minutes per promotion ({:.1}) exceeds charter weekly budget ({:.1})",
                computed_cost.owner_minutes_per_promotion, max_owner_min
            )));
        }
    }
    let uses_graders = plan.stage.iter().any(|s| s.needs == "graders");
    if uses_graders && charter.budget.grading_share.is_some_and(|g| g <= 0.0) {
        return Err(HxCoreError::Epistemic(
            "plan_invalid: budget: plan uses graders but charter grading_share is 0".to_string(),
        ));
    }

    Ok(ValidatedPlan {
        plan,
        computed_cost,
        unresolved_forbidden_blind_spots,
    })
}

/// [`validate_measurement_plan`], and that each limit of the charter is measured by a program
/// (`11-goals-and-judges.md` §4.3, D56). Called where a plan is recorded or adopted; a plan that
/// was adopted before these checks is read without them.
pub fn validate_new_measurement_plan(charter: &Charter, plan_toml: &str) -> Result<ValidatedPlan> {
    let validated = validate_measurement_plan(charter, plan_toml)?;
    let plan = &validated.plan;
    let invalid = |message: String| HxCoreError::Epistemic(format!("plan_invalid: {message}"));

    for tw in &plan.tripwire {
        let stage = plan.stage.iter().find(|st| st.id == tw.stage);
        if let Some(st) = stage.filter(|st| st.stage_type != StageType::Tripwire) {
            return Err(invalid(format!(
                "tripwire '{}': stage '{}' is a {}; a limit needs a stage of type tripwire, which gives a number",
                tw.id,
                st.id,
                st.stage_type.as_str()
            )));
        }
        if let Some(text) = tw.limit.as_deref().map(str::trim) {
            if !charter.limit.iter().any(|l| l.text.trim() == text) {
                return Err(invalid(format!(
                    "tripwire '{}': the charter has no limit '{text}'",
                    tw.id
                )));
            }
        }
    }
    // Under kind `program` a program must give the number, on every entry.
    let any = |_: &PlanStage| true;
    let unmeasured = match plan.plan.kind {
        JudgeKind::Program => unread_limits(charter, Some(plan)),
        _ => limits_without(charter, Some(plan), any),
    };
    if let Some(text) = unmeasured.first() {
        return Err(invalid(format!(
            "limit '{text}' has no tripwire that measures it"
        )));
    }

    for p in &plan.planted {
        let Some(catcher) = p.caught_by.as_deref() else {
            continue;
        };
        let known = match catcher.split_once(':') {
            Some(("gate", id)) => plan
                .stage
                .iter()
                .any(|st| st.id == id && st.stage_type == StageType::Gate),
            Some(("tripwire", id)) => plan.tripwire.iter().any(|tw| tw.id == id),
            _ => false,
        };
        if !known || p.expect != "worse" {
            return Err(invalid(format!(
                "planted '{}': caught_by '{catcher}' must name a gate or a tripwire of the plan, on a case expected 'worse'",
                p.id
            )));
        }
    }
    Ok(validated)
}

/// The limits of the charter that no program of the plan measures. `hx judge lock` refuses to
/// lock over them, whatever the kind (`11-goals-and-judges.md` §4.3).
pub fn unread_limits<'a>(charter: &'a Charter, plan: Option<&MeasurementPlan>) -> Vec<&'a str> {
    limits_without(charter, plan, |st| {
        st.stage_type == StageType::Tripwire
            && st.part == StagePart::Working
            && st.cmd.as_deref().is_some_and(|c| !c.trim().is_empty())
    })
}

fn limits_without<'a>(
    charter: &'a Charter,
    plan: Option<&MeasurementPlan>,
    reads: impl Fn(&PlanStage) -> bool,
) -> Vec<&'a str> {
    let mut left: Vec<&str> = charter.limit.iter().map(|l| l.text.trim()).collect();
    for plan in plan.into_iter() {
        for tw in &plan.tripwire {
            let stage = plan.stage.iter().find(|st| st.id == tw.stage);
            // With one limit there is nothing to choose; with several the wire must say which.
            let limit = match tw.limit.as_deref().map(str::trim) {
                None if charter.limit.len() == 1 => charter.limit[0].text.trim(),
                None => continue,
                Some(text) => text,
            };
            if stage.is_some_and(&reads) {
                left.retain(|text| *text != limit);
            }
        }
    }
    left
}

/// Computes plan costs strictly from the `[[stage]]` list and `[anchors]`.
pub fn compute_plan_cost(plan: &MeasurementPlan) -> ComputedPlanCost {
    let mut per_job_seconds = 0.0_f64;
    let mut per_job_sessions = 0.0_f64;
    let mut per_job_money = 0.0_f64;
    let mut per_job_eval_seconds = 0.0_f64;

    for st in &plan.stage {
        if st.part == StagePart::Working {
            per_job_seconds += st.cost.seconds;
            per_job_sessions += st.cost.sessions;
            per_job_money += st.cost.money;
            if st.needs == "evaluator" {
                per_job_eval_seconds += st.cost.seconds;
            }
        }
    }

    let per_verdict_expected_seconds = per_job_seconds * EXPECTED_JOBS_PER_VERDICT;
    let per_verdict_expected_sessions = per_job_sessions * EXPECTED_JOBS_PER_VERDICT;
    let per_verdict_expected_money = per_job_money * EXPECTED_JOBS_PER_VERDICT;
    let expected_evaluator_hours_per_verdict =
        (per_job_eval_seconds * EXPECTED_JOBS_PER_VERDICT) / 3600.0;

    // Derive owner minutes from anchors/pairs (never trusting a lower self-reported cost).
    let (owner_minutes_setup, owner_minutes_per_promotion) = if let Some(ref a) = plan.anchors {
        let total_setup_pairs = a.test_pairs + a.fit_pairs + a.retest_pairs + a.audit_pairs;
        let setup_min = (total_setup_pairs as f64) * 1.0;
        let promo_pairs = plan
            .decision
            .as_ref()
            .and_then(|d| d.pairs_per_job)
            .unwrap_or(12)
            .min(12);
        let promo_min = (promo_pairs as f64) * 1.0;
        (setup_min, promo_min)
    } else {
        (0.0, 0.0)
    };

    ComputedPlanCost {
        per_job_seconds,
        per_job_sessions,
        per_job_money,
        per_verdict_expected_seconds,
        per_verdict_expected_sessions,
        per_verdict_expected_money,
        expected_evaluator_hours_per_verdict,
        owner_minutes_setup,
        owner_minutes_per_promotion,
    }
}

/// Formats two validated plans side by side for owner comparison (`11-goals-and-judges.md` §4.4, M5-08).
pub fn format_plans_side_by_side(
    id_a: &str,
    plan_a: &ValidatedPlan,
    id_b: &str,
    plan_b: &ValidatedPlan,
) -> String {
    format!(
        "Plan comparison: {id_a} vs {id_b}\n\
         - kind: {} vs {}\n\
         - sessions/verdict (computed): {:.1} vs {:.1}\n\
         - seconds/verdict (computed): {:.1} vs {:.1}\n\
         - owner_min setup / promotion: {:.0}/{:.0} vs {:.0}/{:.0}\n\
         - exploits listed: {} vs {}\n\
         - blind_spots listed: {} vs {}\n",
        plan_a.plan.plan.kind.as_str(),
        plan_b.plan.plan.kind.as_str(),
        plan_a.computed_cost.per_verdict_expected_sessions,
        plan_b.computed_cost.per_verdict_expected_sessions,
        plan_a.computed_cost.per_verdict_expected_seconds,
        plan_b.computed_cost.per_verdict_expected_seconds,
        plan_a.computed_cost.owner_minutes_setup,
        plan_a.computed_cost.owner_minutes_per_promotion,
        plan_b.computed_cost.owner_minutes_setup,
        plan_b.computed_cost.owner_minutes_per_promotion,
        plan_a.plan.exploit.len(),
        plan_b.plan.exploit.len(),
        plan_a.plan.blind_spot.len(),
        plan_b.plan.blind_spot.len(),
    )
}

/// Adopts a validated measurement plan for `goal_id`: creates the judge record in state
/// `proposed` and writes `done.rule` + `state = 'active'` into the charter (`11-goals-and-judges.md` §4.4).
/// Owner-only!
pub fn adopt_measurement_plan(
    ledger: &mut Ledger,
    goal_id: &str,
    plan_id: &str,
    judge_id: &str,
    version: u64,
    validated: &ValidatedPlan,
    by: &str,
) -> Result<(EventRecord, EventRecord)> {
    if by != "owner" {
        return Err(HxCoreError::Epistemic(format!(
            "only 'owner' may adopt a measurement plan, got by='{by}' (D43)"
        )));
    }
    let done_rule = validated
        .plan
        .decision
        .as_ref()
        .and_then(|d| d.done_rule.as_ref())
        .ok_or_else(|| HxCoreError::Epistemic("validated plan missing done_rule".to_string()))?;

    let judge_ev = ledger.append(
        "judge.changed",
        by,
        json!({
            "id": judge_id,
            "goal": goal_id,
            "state": JudgeState::Proposed.as_str(),
            "plan": plan_id,
            "version": version,
            "kind": validated.plan.plan.kind.as_str(),
            "audit_uses_max": validated.plan.audit.as_ref().map(|a| a.uses_max).unwrap_or(20),
        }),
    )?;

    let charter_ev = ledger.append(
        "charter.changed",
        by,
        json!({
            "id": goal_id,
            "state": "active",
            "done_rule": done_rule,
            "reason": format!("adopted plan {plan_id} as judge {judge_id}"),
        }),
    )?;

    Ok((judge_ev, charter_ev))
}

// ---------------------------------------------------------------------------
// JudgeLock JSON object & disk-hash verification (Spec 11 §7.2, M5-02, M5-T10)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedFileEntry {
    pub path: String,
    pub x: bool,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedAnchors {
    pub set: String,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedGrader {
    pub family: String,
    pub provider: String,
    pub model: String,
    pub tool_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedAudit {
    pub hash: String,
    pub cases: usize,
    pub by_source: BTreeMap<String, usize>,
    pub uses_max: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedExploit {
    pub id: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// Complete JSON lock object (`docs/spec/11-goals-and-judges.md` §7.2).
/// Its canonical JSON SHA-256 is the `judge_lock` hash stored on every series and verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JudgeLock {
    pub v: u32,
    pub judge: String,
    pub goal: String,
    pub version: u64,
    pub kind: JudgeKind,
    pub plan: String,
    pub files: Vec<LockedFileEntry>,
    pub verdict_rule: String,
    pub protocol_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchors: Option<LockedAnchors>,
    #[serde(default)]
    pub graders: Vec<LockedGrader>,
    pub audit: LockedAudit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_commitment: Option<String>,
    pub report: String,
    #[serde(default)]
    pub exploits: Vec<LockedExploit>,
    #[serde(default)]
    pub blind_spots: Vec<String>,
    pub locked_by: String,
}

impl JudgeLock {
    /// The text whose SHA-256 is the lock hash. Stored as a blob, it is found by that hash.
    pub fn canonical_json(&self) -> Result<String> {
        let mut normalized = self.clone();
        normalized.files.sort_by(|a, b| a.path.cmp(&b.path));
        to_canonical_json(&serde_json::to_value(&normalized)?)
    }

    /// Computes the canonical SHA-256 lock hash (`lock_hash`).
    pub fn lock_hash(&self) -> Result<String> {
        Ok(sha256_hex(self.canonical_json()?.as_bytes()))
    }

    /// The lock object with this hash, or `None` if the ledger does not hold it under its hash
    /// (a judge locked before locks were stored that way).
    pub fn load(ledger: &Ledger, lock_hash: &str) -> Option<Self> {
        serde_json::from_slice(&ledger.read_blob(lock_hash).ok()?).ok()
    }

    /// Whether this lock covers the `pack.toml` with this hash (`11-goals-and-judges.md` §7.2).
    pub fn covers_pack_toml(&self, sha256: &str) -> bool {
        self.files
            .iter()
            .any(|f| f.path == "pack.toml" && f.sha256 == sha256)
    }

    /// Validates lock preconditions (`11-goals-and-judges.md` §6.3, §7.1, §7.2, M5-T09, M5-T12):
    /// - `locked_by` must be `"owner"`,
    /// - zero exploits in state `"open"`,
    /// - if `has_leg_written_stages` (or `kind != Program`), audit must contain at least one case
    ///   from a source no leg wrote (`owner` or `outcome`),
    /// - for `pairwise`, `anchors` must be present.
    pub fn validate_for_lock(&self, has_leg_written_stages: bool) -> Result<()> {
        if self.locked_by != "owner" {
            return Err(HxCoreError::Epistemic(format!(
                "judge lock must have locked_by='owner', got '{}'",
                self.locked_by
            )));
        }
        if let Some(open_exp) = self.exploits.iter().find(|e| e.state == "open") {
            return Err(HxCoreError::Epistemic(format!(
                "cannot lock judge '{}': exploit '{}' is still 'open' (D46)",
                self.judge, open_exp.id
            )));
        }
        if self.kind == JudgeKind::Pairwise && self.anchors.is_none() {
            return Err(HxCoreError::Epistemic(format!(
                "cannot lock pairwise judge '{}': missing outside anchor set (D44)",
                self.judge
            )));
        }
        if has_leg_written_stages || self.kind != JudgeKind::Program {
            let non_leg_cases = self.audit.by_source.get("owner").copied().unwrap_or(0)
                + self.audit.by_source.get("outcome").copied().unwrap_or(0);
            if non_leg_cases == 0 {
                return Err(HxCoreError::Epistemic(format!(
                    "cannot lock judge '{}': audit has zero cases from a source no leg wrote ('owner' or 'outcome') (D47)",
                    self.judge
                )));
            }
        }
        Ok(())
    }

    /// Verifies that every file listed in `self.files` exists under `pack_dir` with the exact
    /// recorded SHA-256 digest and executable bit (`lock_mismatch` on any change — M5-T10).
    ///
    /// Enforces relative-only, no-`..`, no-symlink (on any path component), and canonical
    /// containment strictly inside `pack_dir`.
    pub fn verify_files_on_disk(&self, pack_dir: &Path) -> Result<()> {
        for entry in &self.files {
            let (full, meta) =
                crate::pack::resolve_safe_pack_file(pack_dir, "lock_mismatch", &entry.path, false)
                    .map_err(|e| {
                        HxCoreError::PackValidation(format!(
                            "lock_mismatch: locked file '{}' failed path/disk check: {e}",
                            entry.path
                        ))
                    })?;
            let actual_x = is_executable_metadata(&meta);
            if actual_x != entry.x {
                return Err(HxCoreError::PackValidation(format!(
                    "lock_mismatch: executable bit changed on '{}' (expected {}, got {})",
                    entry.path, entry.x, actual_x
                )));
            }
            let bytes = fs::read(&full).map_err(|e| HxCoreError::io_path(&full, e))?;
            let actual_hash = sha256_hex(&bytes);
            if actual_hash != entry.sha256 {
                return Err(HxCoreError::PackValidation(format!(
                    "lock_mismatch: file '{}' hash changed (expected {}, got {})",
                    entry.path, entry.sha256, actual_hash
                )));
            }
        }
        Ok(())
    }

    /// Builds a [`LockedFileEntry`] by hashing a relative file path inside `pack_dir`.
    /// Rejects absolute paths, `..`, symlinks, and any path escaping `pack_dir`.
    pub fn hash_file_on_disk(pack_dir: &Path, rel_path: &str) -> Result<LockedFileEntry> {
        let (full, meta) =
            crate::pack::resolve_safe_pack_file(pack_dir, "judge_lock.file", rel_path, false)?;
        let bytes = fs::read(&full).map_err(|e| HxCoreError::io_path(&full, e))?;
        Ok(LockedFileEntry {
            path: rel_path.to_string(),
            x: is_executable_metadata(&meta),
            sha256: sha256_hex(&bytes),
        })
    }
}

// ---------------------------------------------------------------------------
// Origin/rung permission matrix (Spec 11 §8, M5-03, M5-T14)
// ---------------------------------------------------------------------------

/// Actions that a verdict outcome may attempt to create (`11-goals-and-judges.md` §8 table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictAction {
    OrderQueue,
    BecomeProvisionalPiece,
    ConfirmWorkingBase,
    ConfirmOwnerBase,
    SupportClosure,
    CountTowardDone,
    LeadToWorldAction,
}

/// Separation marks that require an owner check before confirming a base (`11-goals-and-judges.md` §7.3 & §8).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerdictMarks {
    pub audit_author: bool,
    pub author_overlap: bool,
    pub single_family: bool,
}

impl VerdictMarks {
    pub fn any(self) -> bool {
        self.audit_author || self.author_overlap || self.single_family
    }
}

/// Derives the verdict origin strictly from the judge kind and whether the owner or a graded stage
/// produced the deciding outcome (`11-goals-and-judges.md` §5.3 & §8, D50).
pub fn derive_verdict_origin(
    judge_kind: JudgeKind,
    graded_by_owner: bool,
    decided_by_graded_stage: bool,
) -> EvidenceOrigin {
    if decided_by_graded_stage {
        return EvidenceOrigin::Graded;
    }
    match judge_kind {
        JudgeKind::Program => EvidenceOrigin::Measured,
        JudgeKind::Pairwise => {
            if graded_by_owner {
                EvidenceOrigin::Owner
            } else {
                EvidenceOrigin::Graded
            }
        }
        JudgeKind::Blocks => EvidenceOrigin::Observed,
    }
}

/// Enforces EVERY cell of the origin/rung permission matrix in `docs/spec/11-goals-and-judges.md` §8
/// (M5-03, M5-T14).
///
/// Returns `Ok(())` when the action is permitted, or `Err(reason)` naming the violated rule.
#[allow(clippy::too_many_arguments)]
pub fn verdict_permission_check(
    origin: EvidenceOrigin,
    rung: MetricRung,
    judge_kind: JudgeKind,
    relation_state: Option<RelationState>,
    marks: VerdictMarks,
    audit_passed: bool,
    owner_confirmed: bool,
    action: VerdictAction,
) -> std::result::Result<(), String> {
    let relation_proven = relation_state == Some(RelationState::Proven);
    let mark_blocks_base = marks.any() && !owner_confirmed;

    match origin {
        EvidenceOrigin::Derived | EvidenceOrigin::Read | EvidenceOrigin::Guessed => match action {
            VerdictAction::OrderQueue => Ok(()),
            _ => Err(format!(
                "origin '{}' may only order the queue, never perform {:?}",
                origin.as_str(),
                action
            )),
        },
        EvidenceOrigin::Measured => match rung {
            MetricRung::Outcome => match action {
                VerdictAction::OrderQueue
                | VerdictAction::BecomeProvisionalPiece
                | VerdictAction::SupportClosure
                | VerdictAction::CountTowardDone
                | VerdictAction::LeadToWorldAction => Ok(()),
                VerdictAction::ConfirmWorkingBase | VerdictAction::ConfirmOwnerBase => {
                    if !audit_passed {
                        Err("confirming a base requires the audit to pass".to_string())
                    } else if mark_blocks_base {
                        Err("verdict with separation mark requires owner confirmation to confirm a base".to_string())
                    } else {
                        Ok(())
                    }
                }
            },
            MetricRung::Local | MetricRung::Leading => match action {
                VerdictAction::OrderQueue
                | VerdictAction::BecomeProvisionalPiece
                | VerdictAction::SupportClosure => Ok(()),
                VerdictAction::CountTowardDone => {
                    Err("a local/leading metric never counts toward 'done'".to_string())
                }
                VerdictAction::LeadToWorldAction => {
                    if relation_proven {
                        Ok(())
                    } else {
                        Err("a local metric cannot lead to a world action until its relation is 'proven'".to_string())
                    }
                }
                VerdictAction::ConfirmWorkingBase | VerdictAction::ConfirmOwnerBase => {
                    if !audit_passed {
                        return Err("confirming a base requires the audit to pass".to_string());
                    }
                    if mark_blocks_base {
                        return Err("verdict with separation mark requires owner confirmation to confirm a base".to_string());
                    }
                    match judge_kind {
                        JudgeKind::Program => Ok(()),
                        JudgeKind::Blocks | JudgeKind::Pairwise => {
                            if relation_proven {
                                Ok(())
                            } else {
                                Err(format!(
                                    "under '{}' judge, a local metric confirms no base until its relation is 'proven'",
                                    judge_kind.as_str()
                                ))
                            }
                        }
                    }
                }
            },
        },
        EvidenceOrigin::Graded => match action {
            VerdictAction::OrderQueue | VerdictAction::BecomeProvisionalPiece => Ok(()),
            VerdictAction::ConfirmWorkingBase => {
                if !audit_passed {
                    Err("confirming a working base requires the audit to pass".to_string())
                } else if mark_blocks_base {
                    Err("verdict with separation mark requires owner confirmation to confirm a base".to_string())
                } else {
                    Ok(())
                }
            }
            VerdictAction::ConfirmOwnerBase => {
                if !audit_passed {
                    Err("confirming a base requires the audit to pass".to_string())
                } else if !owner_confirmed {
                    Err(
                        "graded verdict requires owner's blind check for owner-confirmed base"
                            .to_string(),
                    )
                } else {
                    Ok(())
                }
            }
            VerdictAction::SupportClosure => {
                Err("graded verdict never supports a closure (it lowers priority only)".to_string())
            }
            VerdictAction::CountTowardDone => {
                Err("graded verdict never counts toward 'done'".to_string())
            }
            VerdictAction::LeadToWorldAction => {
                if owner_confirmed {
                    Ok(())
                } else {
                    Err(
                        "graded verdict cannot lead to a world action until owner-confirmed"
                            .to_string(),
                    )
                }
            }
        },
        EvidenceOrigin::Observed => match action {
            VerdictAction::OrderQueue | VerdictAction::BecomeProvisionalPiece => Ok(()),
            VerdictAction::ConfirmWorkingBase | VerdictAction::ConfirmOwnerBase => {
                if !audit_passed {
                    Err("confirming a base requires the audit to pass".to_string())
                } else if mark_blocks_base {
                    Err("verdict with separation mark requires owner confirmation to confirm a base".to_string())
                } else {
                    Ok(())
                }
            }
            VerdictAction::SupportClosure => Err(
                "observed verdict never supports a closure (it lowers priority only)".to_string(),
            ),
            VerdictAction::CountTowardDone => {
                if rung == MetricRung::Outcome {
                    Ok(())
                } else {
                    Err(format!(
                        "observed verdict on rung '{}' does not count toward 'done' (requires 'outcome')",
                        rung.as_str()
                    ))
                }
            }
            VerdictAction::LeadToWorldAction => Ok(()),
        },
        EvidenceOrigin::Owner => match action {
            VerdictAction::OrderQueue
            | VerdictAction::BecomeProvisionalPiece
            | VerdictAction::SupportClosure
            | VerdictAction::LeadToWorldAction => Ok(()),
            VerdictAction::ConfirmWorkingBase | VerdictAction::ConfirmOwnerBase => {
                if mark_blocks_base {
                    Err("verdict with separation mark requires owner confirmation".to_string())
                } else {
                    Ok(())
                }
            }
            VerdictAction::CountTowardDone => {
                if rung == MetricRung::Outcome {
                    Ok(())
                } else {
                    Err(format!(
                        "owner verdict on rung '{}' does not count toward 'done' (requires 'outcome')",
                        rung.as_str()
                    ))
                }
            }
        },
    }
}
