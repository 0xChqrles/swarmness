//! M4 Experiment Runner (M4-01), Two-Sides-on-One-Card E2 Harness (M4-03),
//! and Keep/Cut/Default Decision Applicator (M4-04).
//!
//! Implements the six experiment rules of `docs/experiments.md`:
//! 1. Size and decision rule are written to the ledger BEFORE an experiment starts;
//!    any plan change after start is refused.
//! 2. Arms run in the same period and share the queue equally.
//! 3. Random assignment is performed deterministically by a program with its seed recorded/printed.
//! 4. Gains count ONLY when the judge says `accepted`; card jobs, card hours, quota, and unused
//!    slots are reported for every arm.
//! 5. Harness score is confirmed gain per card-hour (plus per card job and per % weekly quota).
//! 6. No experiment publishes anything or uses the official evaluator.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use hx_core::{to_canonical_json, Ledger};
use hx_judge::{judge, ArmRole, JobErrorSource, JobState, Outcome, TrialInput, VerdictPlan};

use crate::common::{BenchError, Result};

/// Ledger `state` key storing the active harness default mode and component switches (M4-04).
pub const HARNESS_MODE_CONFIG_KEY: &str = "harness_mode_config";

/// Lifecycle states of an experiment (`docs/spec/02-data-model.md` §5.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentState {
    Planned,
    Running,
    Ended,
    Dropped,
}

impl ExperimentState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Running => "running",
            Self::Ended => "ended",
            Self::Dropped => "dropped",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "planned" => Ok(Self::Planned),
            "running" => Ok(Self::Running),
            "ended" => Ok(Self::Ended),
            "dropped" => Ok(Self::Dropped),
            other => Err(BenchError::InvalidJob(format!(
                "unknown experiment state '{other}'"
            ))),
        }
    }
}

/// Pre-committed decision rule recorded inside an [`ExperimentPlan`] before start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionRule {
    /// E1: select the arm with highest confirmed gain per card job (tie-break by per-% weekly quota,
    /// then lexicographical name for determinism).
    BestFamilyByCardJob,
    /// E2: swarm wins default mode ONLY if it wins >= 2 of 3 blocks and loses 0; otherwise relay.
    TwoOfThreeBlocksNoLoss,
    /// E3: keep treatment arm if confirmed gain per card job is no worse than control (`>= -tolerance`).
    KeepIfNoWorse {
        treatment_arm: String,
        control_arm: String,
        tolerance: f64,
    },
    /// E4 / E5 / E6: keep or add treatment arm ONLY if confirmed gain per card job strictly exceeds
    /// control by at least `min_margin` (ties favor simpler control / drop component).
    RequireStrictlyBetter {
        treatment_arm: String,
        control_arm: String,
        min_margin: f64,
    },
    /// Generic two-arm comparison with a minimum difference threshold; within threshold => `no_difference`.
    DifferenceThreshold {
        arm_a: String,
        arm_b: String,
        min_diff: f64,
    },
}

/// Pre-registered experiment plan stored as a ledger blob BEFORE the first leg or job (Rule 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExperimentPlan {
    pub id: String,
    pub question: String,
    pub arms: Vec<String>,
    pub size: usize,
    pub decision_rule_text: String,
    pub decision_rule: DecisionRule,
    pub seed: u64,
    #[serde(default)]
    pub component: Option<String>,
}

/// Stored metadata for a planned experiment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedExperiment {
    pub id: String,
    pub plan_blob_hash: String,
    pub planned_seq: u64,
    pub planned_ts: String,
    pub seed: u64,
}

/// Deterministic seeded arm assignment stored as a ledger blob when entering `running` (Rule 3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArmAssignment {
    pub experiment_id: String,
    pub seed: u64,
    pub assignments: Vec<UnitArmAssignment>,
    pub counts_by_arm: BTreeMap<String, usize>,
    pub assignment_blob_hash: String,
    pub running_seq: u64,
    pub running_ts: String,
    pub printed_seed_line: String,
}

/// One unit (question/pair/block) assigned to an arm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitArmAssignment {
    pub unit_id: String,
    pub arm: String,
    pub slot_index: usize,
}

/// One measured observation attributed to an arm (Rule 4: only `Outcome::Accepted` counts as gain!).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArmObservation {
    pub unit_id: String,
    pub arm: String,
    pub outcome: Outcome,
    pub measured_gain: f64,
    pub card_jobs: usize,
    pub unused_slots: usize,
    pub card_hours: f64,
    pub quota_pct: f64,
    #[serde(default)]
    pub distinct_mechanisms: Vec<String>,
    #[serde(default)]
    pub adviser_token_share: Option<f64>,
    #[serde(default)]
    pub record_id: Option<String>,
}

/// Aggregated metrics reported for each arm of an experiment (Rules 4 & 5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArmMetrics {
    pub arm: String,
    pub observations: usize,
    pub accepted_count: usize,
    pub non_accepted_count: usize,
    pub confirmed_gain: f64,
    pub card_jobs: usize,
    pub unused_slots: usize,
    pub card_hours: f64,
    pub quota_pct: f64,
    pub confirmed_gain_per_card_job: f64,
    pub confirmed_gain_per_card_hour: f64,
    pub confirmed_gain_per_quota_pct: f64,
    pub distinct_mechanisms_count: usize,
    pub mean_adviser_token_share: Option<f64>,
}

/// Concluded experiment report stored as a ledger blob under `experiment.changed` (`state: ended`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExperimentReport {
    pub id: String,
    pub question: String,
    pub seed: u64,
    pub plan_blob_hash: String,
    pub assignment_blob_hash: Option<String>,
    pub planned_seq: u64,
    pub first_activity_seq: Option<u64>,
    pub arms: Vec<ArmMetrics>,
    pub decision: String,
    pub decision_supported: bool,
    pub decision_reason: String,
    pub result_blob_hash: String,
}

/// Ledger audit proof for M4-T01: verifies plan-before-first-job, immutability after running,
/// and terminal state (`ended` or `dropped` with reason).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExperimentAudit {
    pub id: String,
    pub state: ExperimentState,
    pub planned_seq: u64,
    pub planned_ts: String,
    pub first_activity_seq: Option<u64>,
    pub first_activity_ts: Option<String>,
    pub plan_before_first_activity: bool,
    pub plan_immutable_after_running: bool,
    pub plan_blob_hash: String,
    pub result_blob_hash: Option<String>,
    pub decision: Option<String>,
    pub drop_reason: Option<String>,
}

#[derive(Debug, Clone)]
struct RunningExperimentState {
    plan: ExperimentPlan,
    plan_blob_hash: String,
    planned_seq: u64,
    state: ExperimentState,
    assignment_blob_hash: Option<String>,
    first_activity_seq: Option<u64>,
    observations: Vec<ArmObservation>,
}

/// Deterministic seeded SplitMix64 PRNG (zero external RNG deps, bit-exact across platforms).
#[derive(Debug, Clone)]
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }
}

/// Manages the lifecycle (`planned -> running -> ended | dropped`) of M4 experiments
/// in `hx_core::Ledger` (`docs/experiments.md`, M4-01).
#[derive(Debug, Default)]
pub struct ExperimentRunner {
    experiments: BTreeMap<String, RunningExperimentState>,
}

impl ExperimentRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an experiment plan in the ledger BEFORE any leg or job starts (Rule 1).
    ///
    /// Refuses if an experiment with this `id` is already `running`, `ended`, or `dropped`.
    pub fn plan_experiment(
        &mut self,
        ledger: &mut Ledger,
        plan: ExperimentPlan,
        by: &str,
    ) -> Result<PlannedExperiment> {
        validate_plan(&plan)?;

        // Check both in-memory state and persisted ledger state so a restart can never bypass Rule 1!
        if let Some(existing) = self.experiments.get(&plan.id) {
            if existing.state != ExperimentState::Planned {
                return Err(BenchError::InvalidJob(format!(
                    "plan_locked_after_start: experiment '{}' is already '{}' and its plan cannot be edited",
                    plan.id,
                    existing.state.as_str()
                )));
            }
        }
        if let Some(val) = ledger.get_state(&format!("experiment:{}", plan.id))? {
            if let Some(st) = val.get("state").and_then(Value::as_str) {
                if st != "planned" {
                    return Err(BenchError::InvalidJob(format!(
                        "plan_locked_after_start: experiment '{}' is already '{}' in ledger and its plan cannot be edited",
                        plan.id, st
                    )));
                }
            }
        }

        let plan_val = serde_json::to_value(&plan)?;
        let plan_json = to_canonical_json(&plan_val)?;
        let plan_blob_hash = ledger.store_blob(plan_json.as_bytes())?;

        let ev = ledger.append(
            "experiment.changed",
            by,
            json!({
                "id": plan.id,
                "state": "planned",
                "plan": plan_blob_hash,
                "seed": plan.seed,
            }),
        )?;

        let rec = PlannedExperiment {
            id: plan.id.clone(),
            plan_blob_hash: plan_blob_hash.clone(),
            planned_seq: ev.seq,
            planned_ts: ev.ts.clone(),
            seed: plan.seed,
        };

        self.experiments.insert(
            plan.id.clone(),
            RunningExperimentState {
                plan,
                plan_blob_hash,
                planned_seq: ev.seq,
                state: ExperimentState::Planned,
                assignment_blob_hash: None,
                first_activity_seq: None,
                observations: Vec::new(),
            },
        );

        Ok(rec)
    }

    /// Explicitly attempts to edit an existing experiment's plan.
    ///
    /// Always refused once the experiment has entered `running`, `ended`, or `dropped` (Rule 1).
    pub fn edit_plan(
        &mut self,
        ledger: &mut Ledger,
        updated_plan: ExperimentPlan,
        by: &str,
    ) -> Result<PlannedExperiment> {
        let Some(existing) = self.experiments.get(&updated_plan.id) else {
            return Err(BenchError::InvalidJob(format!(
                "experiment '{}' has not been planned yet",
                updated_plan.id
            )));
        };
        if existing.state != ExperimentState::Planned || existing.first_activity_seq.is_some() {
            return Err(BenchError::InvalidJob(format!(
                "plan_locked_after_start: cannot edit plan for experiment '{}' once state is '{}'",
                updated_plan.id,
                existing.state.as_str()
            )));
        }
        self.plan_experiment(ledger, updated_plan, by)
    }

    /// Deterministically assigns `unit_ids` across the experiment's arms with equal queue share
    /// using the pre-registered `seed`, prints/records the seed, and transitions `planned -> running`.
    pub fn start_with_seeded_assignment(
        &mut self,
        ledger: &mut Ledger,
        experiment_id: &str,
        unit_ids: &[String],
        by: &str,
    ) -> Result<ArmAssignment> {
        let st = self.experiments.get_mut(experiment_id).ok_or_else(|| {
            BenchError::InvalidJob(format!(
                "experiment '{experiment_id}' must be planned before starting"
            ))
        })?;
        if st.state != ExperimentState::Planned {
            return Err(BenchError::InvalidJob(format!(
                "experiment '{experiment_id}' cannot start from state '{}'",
                st.state.as_str()
            )));
        }
        if unit_ids.is_empty() {
            return Err(BenchError::InvalidJob(format!(
                "experiment '{experiment_id}' requires at least one unit to assign"
            )));
        }

        // Balanced randomized block assignment: every arm gets equal queue share (differing by <= 1),
        // with order randomized deterministically by `plan.seed` (Rules 2 & 3).
        let mut rng = SplitMix64::new(st.plan.seed);
        let n_arms = st.plan.arms.len();
        let mut assignments = Vec::with_capacity(unit_ids.len());
        let mut counts_by_arm: BTreeMap<String, usize> =
            st.plan.arms.iter().map(|a| (a.clone(), 0usize)).collect();

        let mut block_arms: Vec<String> = Vec::new();
        for (slot_index, unit_id) in unit_ids.iter().enumerate() {
            if block_arms.is_empty() {
                block_arms = st.plan.arms.clone();
                // Fisher-Yates shuffle using SplitMix64.
                for i in (1..n_arms).rev() {
                    let j = rng.gen_range(i + 1);
                    block_arms.swap(i, j);
                }
            }
            let arm = block_arms.pop().expect("non-empty block");
            *counts_by_arm.entry(arm.clone()).or_insert(0) += 1;
            assignments.push(UnitArmAssignment {
                unit_id: unit_id.clone(),
                arm,
                slot_index,
            });
        }

        let printed_seed_line = format!(
            "experiment={} seed={} (0x{:016x}) assigned {} unit(s) across {} arms (counts={:?})",
            experiment_id,
            st.plan.seed,
            st.plan.seed,
            assignments.len(),
            n_arms,
            counts_by_arm
        );

        let assignment_payload = json!({
            "experiment_id": experiment_id,
            "seed": st.plan.seed,
            "assignments": assignments,
            "counts_by_arm": counts_by_arm,
            "printed_seed_line": printed_seed_line,
        });
        let assignment_blob_hash =
            ledger.store_blob(to_canonical_json(&assignment_payload)?.as_bytes())?;

        let ev = ledger.append(
            "experiment.changed",
            by,
            json!({
                "id": experiment_id,
                "state": "running",
                "plan": st.plan_blob_hash,
                "seed": st.plan.seed,
                "assignment": assignment_blob_hash,
            }),
        )?;

        if ev.seq <= st.planned_seq {
            return Err(BenchError::InvalidJob(format!(
                "invariant violated: running seq {} <= planned seq {}",
                ev.seq, st.planned_seq
            )));
        }

        st.state = ExperimentState::Running;
        st.assignment_blob_hash = Some(assignment_blob_hash.clone());
        st.first_activity_seq = Some(ev.seq);

        Ok(ArmAssignment {
            experiment_id: experiment_id.to_string(),
            seed: st.plan.seed,
            assignments,
            counts_by_arm,
            assignment_blob_hash,
            running_seq: ev.seq,
            running_ts: ev.ts,
            printed_seed_line,
        })
    }

    /// Transitions a planned experiment directly to `running` when arm assignment is fixed by
    /// design (e.g. E2 two-sides race with alternating card slots).
    pub fn start_running(
        &mut self,
        ledger: &mut Ledger,
        experiment_id: &str,
        assignment_summary: Value,
        by: &str,
    ) -> Result<(u64, String)> {
        let st = self.experiments.get_mut(experiment_id).ok_or_else(|| {
            BenchError::InvalidJob(format!(
                "experiment '{experiment_id}' must be planned before starting"
            ))
        })?;
        if st.state != ExperimentState::Planned {
            return Err(BenchError::InvalidJob(format!(
                "experiment '{experiment_id}' cannot start from state '{}'",
                st.state.as_str()
            )));
        }
        let assignment_blob_hash =
            ledger.store_blob(to_canonical_json(&assignment_summary)?.as_bytes())?;
        let ev = ledger.append(
            "experiment.changed",
            by,
            json!({
                "id": experiment_id,
                "state": "running",
                "plan": st.plan_blob_hash,
                "seed": st.plan.seed,
                "assignment": assignment_blob_hash,
            }),
        )?;
        st.state = ExperimentState::Running;
        st.assignment_blob_hash = Some(assignment_blob_hash.clone());
        st.first_activity_seq = Some(ev.seq);
        Ok((ev.seq, assignment_blob_hash))
    }

    /// Records a job/leg observation for one arm of a running experiment (Rule 4).
    ///
    /// Gains count ONLY when `obs.outcome == Outcome::Accepted`.
    pub fn record_observation(&mut self, experiment_id: &str, obs: ArmObservation) -> Result<()> {
        let st = self.experiments.get_mut(experiment_id).ok_or_else(|| {
            BenchError::InvalidJob(format!("unknown experiment '{experiment_id}'"))
        })?;
        if st.state != ExperimentState::Running {
            return Err(BenchError::InvalidJob(format!(
                "experiment '{experiment_id}' is '{}', expected 'running'",
                st.state.as_str()
            )));
        }
        if !st.plan.arms.contains(&obs.arm) {
            return Err(BenchError::InvalidJob(format!(
                "arm '{}' is not declared in experiment '{experiment_id}'",
                obs.arm
            )));
        }
        if !obs.measured_gain.is_finite()
            || !obs.card_hours.is_finite()
            || obs.card_hours < 0.0
            || !obs.quota_pct.is_finite()
            || obs.quota_pct < 0.0
        {
            return Err(BenchError::InvalidJob(
                "observation numeric fields must be finite and non-negative where applicable"
                    .to_string(),
            ));
        }
        st.observations.push(obs);
        Ok(())
    }

    /// Concludes a running experiment using its pre-committed [`DecisionRule`], writes the
    /// result blob, and appends `experiment.changed` (`state: ended`).
    pub fn conclude_experiment(
        &mut self,
        ledger: &mut Ledger,
        experiment_id: &str,
        by: &str,
    ) -> Result<ExperimentReport> {
        let st = self.experiments.get_mut(experiment_id).ok_or_else(|| {
            BenchError::InvalidJob(format!("unknown experiment '{experiment_id}'"))
        })?;
        if st.state != ExperimentState::Running {
            return Err(BenchError::InvalidJob(format!(
                "experiment '{experiment_id}' cannot conclude from state '{}'",
                st.state.as_str()
            )));
        }

        let metrics = aggregate_arm_metrics(&st.plan.arms, &st.observations);
        let (decision, decision_supported, decision_reason) =
            evaluate_decision_rule(&st.plan.decision_rule, &metrics)?;

        let result_payload = json!({
            "id": st.plan.id,
            "question": st.plan.question,
            "seed": st.plan.seed,
            "plan_blob_hash": st.plan_blob_hash,
            "assignment_blob_hash": st.assignment_blob_hash,
            "planned_seq": st.planned_seq,
            "first_activity_seq": st.first_activity_seq,
            "arms": metrics,
            "decision": decision,
            "decision_supported": decision_supported,
            "decision_reason": decision_reason,
        });
        let result_blob_hash = ledger.store_blob(to_canonical_json(&result_payload)?.as_bytes())?;

        let mut ev_data = json!({
            "id": st.plan.id,
            "state": "ended",
            "plan": st.plan_blob_hash,
            "seed": st.plan.seed,
            "result": result_blob_hash,
            "decision": decision,
            "decision_supported": decision_supported,
            "reason": decision_reason,
        });
        if let (Some(obj), Some(ref ah)) = (ev_data.as_object_mut(), &st.assignment_blob_hash) {
            obj.insert("assignment".to_string(), Value::String(ah.clone()));
        }
        ledger.append("experiment.changed", by, ev_data)?;

        st.state = ExperimentState::Ended;

        Ok(ExperimentReport {
            id: st.plan.id.clone(),
            question: st.plan.question.clone(),
            seed: st.plan.seed,
            plan_blob_hash: st.plan_blob_hash.clone(),
            assignment_blob_hash: st.assignment_blob_hash.clone(),
            planned_seq: st.planned_seq,
            first_activity_seq: st.first_activity_seq,
            arms: metrics,
            decision,
            decision_supported,
            decision_reason,
            result_blob_hash,
        })
    }

    /// Concludes E2 from a completed [`TwoSidesRaceReport`], storing the full race report blob
    /// and appending `experiment.changed` (`state: ended`).
    pub fn conclude_e2_from_race(
        &mut self,
        ledger: &mut Ledger,
        experiment_id: &str,
        race: &TwoSidesRaceReport,
        by: &str,
    ) -> Result<ExperimentReport> {
        let st = self.experiments.get_mut(experiment_id).ok_or_else(|| {
            BenchError::InvalidJob(format!("unknown experiment '{experiment_id}'"))
        })?;
        if st.state != ExperimentState::Running {
            return Err(BenchError::InvalidJob(format!(
                "experiment '{experiment_id}' cannot conclude from state '{}'",
                st.state.as_str()
            )));
        }

        let swarm_metrics = ArmMetrics {
            arm: "swarm".to_string(),
            observations: race.blocks.len(),
            accepted_count: race.swarm_wins,
            non_accepted_count: race.blocks.len().saturating_sub(race.swarm_wins),
            confirmed_gain: race.swarm_totals.confirmed_gain,
            card_jobs: race.swarm_totals.card_jobs,
            unused_slots: race.swarm_totals.unused_slots,
            card_hours: race.swarm_totals.card_hours,
            quota_pct: race.swarm_totals.quota_pct,
            confirmed_gain_per_card_job: safe_div(
                race.swarm_totals.confirmed_gain,
                race.swarm_totals.card_jobs as f64,
            ),
            confirmed_gain_per_card_hour: safe_div(
                race.swarm_totals.confirmed_gain,
                race.swarm_totals.card_hours,
            ),
            confirmed_gain_per_quota_pct: safe_div(
                race.swarm_totals.confirmed_gain,
                race.swarm_totals.quota_pct,
            ),
            distinct_mechanisms_count: race.swarm_totals.distinct_mechanisms,
            mean_adviser_token_share: None,
        };
        let relay_metrics = ArmMetrics {
            arm: "relay".to_string(),
            observations: race.blocks.len(),
            accepted_count: race.relay_wins,
            non_accepted_count: race.blocks.len().saturating_sub(race.relay_wins),
            confirmed_gain: race.relay_totals.confirmed_gain,
            card_jobs: race.relay_totals.card_jobs,
            unused_slots: race.relay_totals.unused_slots,
            card_hours: race.relay_totals.card_hours,
            quota_pct: race.relay_totals.quota_pct,
            confirmed_gain_per_card_job: safe_div(
                race.relay_totals.confirmed_gain,
                race.relay_totals.card_jobs as f64,
            ),
            confirmed_gain_per_card_hour: safe_div(
                race.relay_totals.confirmed_gain,
                race.relay_totals.card_hours,
            ),
            confirmed_gain_per_quota_pct: safe_div(
                race.relay_totals.confirmed_gain,
                race.relay_totals.quota_pct,
            ),
            distinct_mechanisms_count: race.relay_totals.distinct_mechanisms,
            mean_adviser_token_share: None,
        };
        let arms = vec![swarm_metrics, relay_metrics];

        let decision = race.default_mode.as_str().to_string();
        let decision_supported = race.default_mode == DefaultMode::Swarm;
        let decision_reason = race.decision_reason.clone();

        let result_payload = json!({
            "id": st.plan.id,
            "question": st.plan.question,
            "seed": st.plan.seed,
            "plan_blob_hash": st.plan_blob_hash,
            "assignment_blob_hash": st.assignment_blob_hash,
            "planned_seq": st.planned_seq,
            "first_activity_seq": st.first_activity_seq,
            "arms": arms,
            "race": race,
            "decision": decision,
            "decision_supported": decision_supported,
            "decision_reason": decision_reason,
        });
        let result_blob_hash = ledger.store_blob(to_canonical_json(&result_payload)?.as_bytes())?;

        let mut ev_data = json!({
            "id": st.plan.id,
            "state": "ended",
            "plan": st.plan_blob_hash,
            "seed": st.plan.seed,
            "result": result_blob_hash,
            "decision": decision,
            "decision_supported": decision_supported,
            "reason": decision_reason,
        });
        if let (Some(obj), Some(ref ah)) = (ev_data.as_object_mut(), &st.assignment_blob_hash) {
            obj.insert("assignment".to_string(), Value::String(ah.clone()));
        }
        ledger.append("experiment.changed", by, ev_data)?;

        st.state = ExperimentState::Ended;

        Ok(ExperimentReport {
            id: st.plan.id.clone(),
            question: st.plan.question.clone(),
            seed: st.plan.seed,
            plan_blob_hash: st.plan_blob_hash.clone(),
            assignment_blob_hash: st.assignment_blob_hash.clone(),
            planned_seq: st.planned_seq,
            first_activity_seq: st.first_activity_seq,
            arms,
            decision,
            decision_supported,
            decision_reason,
            result_blob_hash,
        })
    }

    /// Drops an experiment with an explicit recorded reason (e.g. E4 when relay wins E2).
    pub fn drop_experiment(
        &mut self,
        ledger: &mut Ledger,
        experiment_id: &str,
        reason: &str,
        by: &str,
    ) -> Result<()> {
        if reason.trim().is_empty() {
            return Err(BenchError::InvalidJob(
                "dropping an experiment requires a non-empty reason".to_string(),
            ));
        }
        let st = self.experiments.get_mut(experiment_id).ok_or_else(|| {
            BenchError::InvalidJob(format!(
                "experiment '{experiment_id}' must be planned before dropping"
            ))
        })?;
        if matches!(st.state, ExperimentState::Ended | ExperimentState::Dropped) {
            return Err(BenchError::InvalidJob(format!(
                "experiment '{experiment_id}' is already '{}'",
                st.state.as_str()
            )));
        }

        ledger.append(
            "experiment.changed",
            by,
            json!({
                "id": st.plan.id,
                "state": "dropped",
                "plan": st.plan_blob_hash,
                "seed": st.plan.seed,
                "decision": "dropped",
                "decision_supported": false,
                "reason": reason,
            }),
        )?;
        st.state = ExperimentState::Dropped;
        Ok(())
    }

    /// Returns the current in-memory state of an experiment, if tracked.
    pub fn state_of(&self, experiment_id: &str) -> Option<ExperimentState> {
        self.experiments.get(experiment_id).map(|s| s.state)
    }
}

fn validate_plan(plan: &ExperimentPlan) -> Result<()> {
    if plan.id.trim().is_empty() {
        return Err(BenchError::InvalidJob(
            "experiment plan id must not be empty".to_string(),
        ));
    }
    if plan.question.trim().is_empty() {
        return Err(BenchError::InvalidJob(
            "experiment plan question must not be empty".to_string(),
        ));
    }
    if plan.arms.len() < 2 {
        return Err(BenchError::InvalidJob(format!(
            "experiment '{}' requires at least 2 arms",
            plan.id
        )));
    }
    let unique: BTreeSet<&str> = plan.arms.iter().map(String::as_str).collect();
    if unique.len() != plan.arms.len() {
        return Err(BenchError::InvalidJob(format!(
            "experiment '{}' arm names must be distinct",
            plan.id
        )));
    }
    if plan.size == 0 {
        return Err(BenchError::InvalidJob(format!(
            "experiment '{}' size must be >= 1",
            plan.id
        )));
    }
    if plan.decision_rule_text.trim().is_empty() {
        return Err(BenchError::InvalidJob(format!(
            "experiment '{}' decision_rule_text must not be empty",
            plan.id
        )));
    }
    match &plan.decision_rule {
        DecisionRule::KeepIfNoWorse {
            treatment_arm,
            control_arm,
            tolerance,
        } => {
            if !unique.contains(treatment_arm.as_str()) || !unique.contains(control_arm.as_str()) {
                return Err(BenchError::InvalidJob(format!(
                    "experiment '{}' references unknown arm(s) in KeepIfNoWorse ('{treatment_arm}', '{control_arm}')",
                    plan.id
                )));
            }
            if treatment_arm == control_arm {
                return Err(BenchError::InvalidJob(format!(
                    "experiment '{}' treatment_arm and control_arm must differ",
                    plan.id
                )));
            }
            if !tolerance.is_finite() {
                return Err(BenchError::InvalidJob(format!(
                    "experiment '{}' tolerance must be finite",
                    plan.id
                )));
            }
        }
        DecisionRule::RequireStrictlyBetter {
            treatment_arm,
            control_arm,
            min_margin,
        } => {
            if !unique.contains(treatment_arm.as_str()) || !unique.contains(control_arm.as_str()) {
                return Err(BenchError::InvalidJob(format!(
                    "experiment '{}' references unknown arm(s) in RequireStrictlyBetter ('{treatment_arm}', '{control_arm}')",
                    plan.id
                )));
            }
            if treatment_arm == control_arm {
                return Err(BenchError::InvalidJob(format!(
                    "experiment '{}' treatment_arm and control_arm must differ",
                    plan.id
                )));
            }
            if !min_margin.is_finite() {
                return Err(BenchError::InvalidJob(format!(
                    "experiment '{}' min_margin must be finite",
                    plan.id
                )));
            }
        }
        DecisionRule::DifferenceThreshold {
            arm_a,
            arm_b,
            min_diff,
        } => {
            if !unique.contains(arm_a.as_str()) || !unique.contains(arm_b.as_str()) {
                return Err(BenchError::InvalidJob(format!(
                    "experiment '{}' references unknown arm(s) in DifferenceThreshold ('{arm_a}', '{arm_b}')",
                    plan.id
                )));
            }
            if arm_a == arm_b {
                return Err(BenchError::InvalidJob(format!(
                    "experiment '{}' arm_a and arm_b must differ",
                    plan.id
                )));
            }
            if !min_diff.is_finite() {
                return Err(BenchError::InvalidJob(format!(
                    "experiment '{}' min_diff must be finite",
                    plan.id
                )));
            }
        }
        DecisionRule::BestFamilyByCardJob | DecisionRule::TwoOfThreeBlocksNoLoss => {}
    }
    Ok(())
}

fn safe_div(num: f64, den: f64) -> f64 {
    if den > 0.0 && num.is_finite() && den.is_finite() {
        num / den
    } else {
        0.0
    }
}

fn aggregate_arm_metrics(arms: &[String], observations: &[ArmObservation]) -> Vec<ArmMetrics> {
    let mut out = Vec::with_capacity(arms.len());
    for arm in arms {
        let mut count = 0usize;
        let mut accepted = 0usize;
        let mut non_accepted = 0usize;
        let mut confirmed_gain = 0.0;
        let mut card_jobs = 0usize;
        let mut unused_slots = 0usize;
        let mut card_hours = 0.0;
        let mut quota_pct = 0.0;
        let mut mechanisms: BTreeSet<&str> = BTreeSet::new();
        let mut adviser_shares: Vec<f64> = Vec::new();

        for obs in observations.iter().filter(|o| &o.arm == arm) {
            count += 1;
            card_jobs += obs.card_jobs;
            unused_slots += obs.unused_slots;
            card_hours += obs.card_hours;
            quota_pct += obs.quota_pct;
            if obs.outcome == Outcome::Accepted {
                accepted += 1;
                if obs.measured_gain.is_finite() {
                    confirmed_gain += obs.measured_gain;
                }
                for m in &obs.distinct_mechanisms {
                    if !m.trim().is_empty() {
                        mechanisms.insert(m.as_str());
                    }
                }
            } else {
                non_accepted += 1;
            }
            if let Some(share) = obs.adviser_token_share {
                if share.is_finite() && share >= 0.0 {
                    adviser_shares.push(share);
                }
            }
        }

        let mean_adviser_token_share = if adviser_shares.is_empty() {
            None
        } else {
            Some(adviser_shares.iter().sum::<f64>() / (adviser_shares.len() as f64))
        };

        out.push(ArmMetrics {
            arm: arm.clone(),
            observations: count,
            accepted_count: accepted,
            non_accepted_count: non_accepted,
            confirmed_gain,
            card_jobs,
            unused_slots,
            card_hours,
            quota_pct,
            confirmed_gain_per_card_job: safe_div(confirmed_gain, card_jobs as f64),
            confirmed_gain_per_card_hour: safe_div(confirmed_gain, card_hours),
            confirmed_gain_per_quota_pct: safe_div(confirmed_gain, quota_pct),
            distinct_mechanisms_count: mechanisms.len(),
            mean_adviser_token_share,
        });
    }
    out
}

fn find_arm<'a>(metrics: &'a [ArmMetrics], name: &str) -> Result<&'a ArmMetrics> {
    metrics
        .iter()
        .find(|m| m.arm == name)
        .ok_or_else(|| BenchError::InvalidJob(format!("arm '{name}' not found in metrics")))
}

fn evaluate_decision_rule(
    rule: &DecisionRule,
    metrics: &[ArmMetrics],
) -> Result<(String, bool, String)> {
    match rule {
        DecisionRule::BestFamilyByCardJob => {
            let best = metrics
                .iter()
                .max_by(|a, b| {
                    a.confirmed_gain_per_card_job
                        .total_cmp(&b.confirmed_gain_per_card_job)
                        .then_with(|| {
                            a.confirmed_gain_per_quota_pct
                                .total_cmp(&b.confirmed_gain_per_quota_pct)
                        })
                        .then_with(|| b.arm.cmp(&a.arm))
                })
                .ok_or_else(|| BenchError::InvalidJob("no arms to evaluate".to_string()))?;
            Ok((
                best.arm.clone(),
                true,
                format!(
                    "best family by confirmed gain/card_job is '{}' ({:.4}/job, {:.4}/%quota)",
                    best.arm, best.confirmed_gain_per_card_job, best.confirmed_gain_per_quota_pct
                ),
            ))
        }
        DecisionRule::TwoOfThreeBlocksNoLoss => Err(BenchError::InvalidJob(
            "TwoOfThreeBlocksNoLoss must be concluded via conclude_e2_from_race".to_string(),
        )),
        DecisionRule::KeepIfNoWorse {
            treatment_arm,
            control_arm,
            tolerance,
        } => {
            let t = find_arm(metrics, treatment_arm)?;
            let c = find_arm(metrics, control_arm)?;
            let diff = t.confirmed_gain_per_card_job - c.confirmed_gain_per_card_job;
            if diff >= -tolerance.abs() {
                Ok((
                    "keep".to_string(),
                    true,
                    format!(
                        "treatment '{}' ({:.4}/job) is no worse than control '{}' ({:.4}/job, diff={:+.4})",
                        t.arm, t.confirmed_gain_per_card_job, c.arm, c.confirmed_gain_per_card_job, diff
                    ),
                ))
            } else {
                Ok((
                    "cut".to_string(),
                    false,
                    format!(
                        "treatment '{}' ({:.4}/job) underperformed control '{}' ({:.4}/job, diff={:+.4})",
                        t.arm, t.confirmed_gain_per_card_job, c.arm, c.confirmed_gain_per_card_job, diff
                    ),
                ))
            }
        }
        DecisionRule::RequireStrictlyBetter {
            treatment_arm,
            control_arm,
            min_margin,
        } => {
            let t = find_arm(metrics, treatment_arm)?;
            let c = find_arm(metrics, control_arm)?;
            let diff = t.confirmed_gain_per_card_job - c.confirmed_gain_per_card_job;
            if diff > *min_margin {
                Ok((
                    "keep".to_string(),
                    true,
                    format!(
                        "treatment '{}' ({:.4}/job) beat control '{}' ({:.4}/job) by {:+.4} > {:.4}",
                        t.arm,
                        t.confirmed_gain_per_card_job,
                        c.arm,
                        c.confirmed_gain_per_card_job,
                        diff,
                        min_margin
                    ),
                ))
            } else {
                Ok((
                    "cut".to_string(),
                    false,
                    format!(
                        "treatment '{}' ({:.4}/job) did not beat control '{}' ({:.4}/job) by > {:.4} (diff={:+.4}); tie/worse cuts component",
                        t.arm,
                        t.confirmed_gain_per_card_job,
                        c.arm,
                        c.confirmed_gain_per_card_job,
                        min_margin,
                        diff
                    ),
                ))
            }
        }
        DecisionRule::DifferenceThreshold {
            arm_a,
            arm_b,
            min_diff,
        } => {
            let a = find_arm(metrics, arm_a)?;
            let b = find_arm(metrics, arm_b)?;
            let diff = a.confirmed_gain_per_card_job - b.confirmed_gain_per_card_job;
            if diff.abs() <= min_diff.abs() {
                Ok((
                    "no_difference".to_string(),
                    false,
                    format!(
                        "arms '{}' ({:.4}/job) and '{}' ({:.4}/job) differ by {:+.4} within +/-{:.4}: no difference claimed",
                        a.arm,
                        a.confirmed_gain_per_card_job,
                        b.arm,
                        b.confirmed_gain_per_card_job,
                        diff,
                        min_diff.abs()
                    ),
                ))
            } else if diff > 0.0 {
                Ok((
                    format!("prefer:{}", a.arm),
                    true,
                    format!("arm '{}' beat '{}' by {:+.4}/job", a.arm, b.arm, diff),
                ))
            } else {
                Ok((
                    format!("prefer:{}", b.arm),
                    true,
                    format!("arm '{}' beat '{}' by {:+.4}/job", b.arm, a.arm, -diff),
                ))
            }
        }
    }
}

/// Audits an experiment's complete event history in `events.jsonl` (M4-T01).
pub fn verify_experiment_audit(ledger: &Ledger, experiment_id: &str) -> Result<ExperimentAudit> {
    let events = ledger.all_events()?;
    let exp_events: Vec<_> = events
        .into_iter()
        .filter(|e| {
            e.event_type == "experiment.changed"
                && e.data.get("id").and_then(Value::as_str) == Some(experiment_id)
        })
        .collect();

    if exp_events.is_empty() {
        return Err(BenchError::InvalidJob(format!(
            "no experiment.changed events found for '{experiment_id}'"
        )));
    }

    let mut planned_seq = None;
    let mut planned_ts = None;
    let mut plan_hash_at_running: Option<String> = None;
    let mut latest_plan_hash = String::new();
    let mut first_activity_seq = None;
    let mut first_activity_ts = None;
    let mut plan_immutable_after_running = true;
    let mut final_state = ExperimentState::Planned;
    let mut result_blob_hash = None;
    let mut decision = None;
    let mut drop_reason = None;

    for ev in &exp_events {
        let state_str = ev
            .data
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("planned");
        let st = ExperimentState::parse(state_str)?;
        final_state = st;

        if let Some(p) = ev.data.get("plan").and_then(Value::as_str) {
            if let Some(ref locked) = plan_hash_at_running {
                if p != locked {
                    plan_immutable_after_running = false;
                }
            }
            latest_plan_hash = p.to_string();
        }

        match st {
            ExperimentState::Planned => {
                if plan_hash_at_running.is_some() {
                    plan_immutable_after_running = false;
                }
                planned_seq = Some(ev.seq);
                planned_ts = Some(ev.ts.clone());
            }
            ExperimentState::Running => {
                if first_activity_seq.is_none() {
                    first_activity_seq = Some(ev.seq);
                    first_activity_ts = Some(ev.ts.clone());
                }
                if plan_hash_at_running.is_none() && !latest_plan_hash.is_empty() {
                    plan_hash_at_running = Some(latest_plan_hash.clone());
                }
            }
            ExperimentState::Ended => {
                result_blob_hash = ev
                    .data
                    .get("result")
                    .and_then(Value::as_str)
                    .map(String::from);
                decision = ev
                    .data
                    .get("decision")
                    .and_then(Value::as_str)
                    .map(String::from);
            }
            ExperimentState::Dropped => {
                decision = ev
                    .data
                    .get("decision")
                    .and_then(Value::as_str)
                    .map(String::from);
                drop_reason = ev
                    .data
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(String::from);
            }
        }
    }

    let p_seq = planned_seq.ok_or_else(|| {
        BenchError::InvalidJob(format!("experiment '{experiment_id}' has no planned event"))
    })?;
    let p_ts = planned_ts.unwrap_or_default();

    // Verify plan blob exists and is readable in the blob store.
    if latest_plan_hash.is_empty() || ledger.read_blob(&latest_plan_hash).is_err() {
        return Err(BenchError::InvalidJob(format!(
            "experiment '{experiment_id}' plan blob '{latest_plan_hash}' is missing or unreadable"
        )));
    }

    let plan_before_first_activity = match first_activity_seq {
        Some(a_seq) => p_seq < a_seq,
        None => final_state == ExperimentState::Dropped,
    };

    Ok(ExperimentAudit {
        id: experiment_id.to_string(),
        state: final_state,
        planned_seq: p_seq,
        planned_ts: p_ts,
        first_activity_seq,
        first_activity_ts,
        plan_before_first_activity,
        plan_immutable_after_running,
        plan_blob_hash: latest_plan_hash,
        result_blob_hash,
        decision,
        drop_reason,
    })
}

// ===========================================================================
// M4-03: Two sides on one card (E2 harness: Swarm vs Single Restarting Relay)
// ===========================================================================

/// Which side owns a card slot in E2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RaceSide {
    Swarm,
    Relay,
}

impl RaceSide {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Swarm => "swarm",
            Self::Relay => "relay",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::Swarm => Self::Relay,
            Self::Relay => Self::Swarm,
        }
    }
}

/// Default harness operating mode decided by E2 (M4-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultMode {
    Swarm,
    Relay,
}

impl DefaultMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Swarm => "swarm",
            Self::Relay => "relay",
        }
    }
}

/// What a side does when its alternating card slot arrives.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SlotWork {
    /// Measure a candidate improvement (`gain` above current side champion, `card_hours`, `quota_pct`).
    MeasureCandidate {
        candidate_label: String,
        true_gain: f64,
        accepted: bool,
        card_hours: f64,
        quota_pct: f64,
        mechanism: Option<String>,
    },
    /// Nothing ready to measure: slot is given to a null run and counted in `unused_slots`.
    IdleNullRun { card_hours: f64, quota_pct: f64 },
}

/// One card slot executed inside an E2 block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotRecord {
    pub slot_index: usize,
    pub owner: RaceSide,
    pub is_null_run: bool,
    pub candidate_label: Option<String>,
    pub accepted_gain: f64,
    pub card_hours: f64,
    pub quota_pct: f64,
}

/// Result of racing the two sides' trees at the end of a block for up to 8 jobs
/// using the normal `hx_judge::judge` verdict rule (looks `[2, 4, 8]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockRaceWinner {
    SwarmWin,
    RelayWin,
    Tie,
}

/// Complete record of one E2 block (typically 24h in real runs, configurable slot count in tests).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TwoSidesBlockReport {
    pub block_index: usize,
    pub starting_side: RaceSide,
    pub slots: Vec<SlotRecord>,
    pub strict_alternation_verified: bool,
    pub swarm_tree_score: f64,
    pub relay_tree_score: f64,
    pub swarm_card_jobs: usize,
    pub swarm_unused_slots: usize,
    pub swarm_quota_pct: f64,
    pub relay_card_jobs: usize,
    pub relay_unused_slots: usize,
    pub relay_quota_pct: f64,
    pub final_race_jobs: usize,
    pub final_race_outcome: Outcome,
    pub final_race_mean: Option<f64>,
    pub final_race_se: Option<f64>,
    pub winner: BlockRaceWinner,
}

/// Aggregate totals for one side across all blocks of E2.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SideTotals {
    pub confirmed_gain: f64,
    pub card_jobs: usize,
    pub unused_slots: usize,
    pub card_hours: f64,
    pub quota_pct: f64,
    pub distinct_mechanisms: usize,
}

/// Complete report for [`TwoSidesRace`] across all blocks (M4-03).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TwoSidesRaceReport {
    pub champion_commit: String,
    pub champion_score: f64,
    pub control_family: String,
    pub seed: u64,
    pub swarm_ledger_dir: PathBuf,
    pub relay_ledger_dir: PathBuf,
    pub ledgers_isolated: bool,
    pub strict_alternation_all_blocks: bool,
    pub blocks: Vec<TwoSidesBlockReport>,
    pub swarm_wins: usize,
    pub relay_wins: usize,
    pub ties: usize,
    pub swarm_totals: SideTotals,
    pub relay_totals: SideTotals,
    pub default_mode: DefaultMode,
    pub decision_reason: String,
}

/// Configuration for [`TwoSidesRace`].
#[derive(Debug, Clone)]
pub struct TwoSidesRaceConfig {
    pub swarm_home: PathBuf,
    pub relay_home: PathBuf,
    pub champion_commit: String,
    pub champion_artifact: String,
    pub champion_score: f64,
    pub control_family: String,
    pub job_error: f64,
    pub smallest_gain: f64,
    pub seed: u64,
}

/// Input schedule for one E2 block.
#[derive(Debug, Clone)]
pub struct TwoSidesBlockSchedule {
    pub slots_per_side: usize,
    pub swarm_slots: Vec<SlotWork>,
    pub relay_slots: Vec<SlotWork>,
    /// Optional explicit per-job noise perturbations (length <= 8) for deterministic race tests.
    pub race_job_noise: Vec<f64>,
}

/// E2 two-sides-on-one-card race harness (M4-03):
/// - Separate ledgers for `swarm` and `relay` seeded from the exact same champion.
/// - Strict alternating card slots (`Swarm`, `Relay`, `Swarm`, `Relay`, ...).
/// - Idle side gives its slot to a null run and reports `unused_slots`.
/// - Neither side can read the other's records.
/// - Final block race up to 8 jobs via pure `hx_judge::judge` (`looks = [2, 4, 8]`).
/// - E2 decision rule: swarm must win >= 2 blocks and lose 0; otherwise relay (ties go to relay).
pub struct TwoSidesRace {
    cfg: TwoSidesRaceConfig,
    swarm_ledger: Ledger,
    relay_ledger: Ledger,
}

impl TwoSidesRace {
    /// Initializes both isolated side ledgers from the exact same champion.
    pub fn open(cfg: TwoSidesRaceConfig) -> Result<Self> {
        if cfg.swarm_home == cfg.relay_home {
            return Err(BenchError::InvalidJob(
                "E2 isolation violation: swarm_home and relay_home must be distinct directories"
                    .to_string(),
            ));
        }
        let mut swarm_ledger = Ledger::open(&cfg.swarm_home)?;
        let mut relay_ledger = Ledger::open(&cfg.relay_home)?;

        // Seed both isolated ledgers from the exact same starting champion.
        seed_side_champion(&mut swarm_ledger, &cfg, RaceSide::Swarm)?;
        seed_side_champion(&mut relay_ledger, &cfg, RaceSide::Relay)?;

        Ok(Self {
            cfg,
            swarm_ledger,
            relay_ledger,
        })
    }

    /// Verifies that the two sides' ledger roots are completely disjoint and neither ledger
    /// contains any marker or event belonging to the other side.
    pub fn verify_isolation(&self) -> Result<bool> {
        let swarm_root = std::fs::canonicalize(self.swarm_ledger.home_dir())
            .unwrap_or_else(|_| self.swarm_ledger.home_dir().to_path_buf());
        let relay_root = std::fs::canonicalize(self.relay_ledger.home_dir())
            .unwrap_or_else(|_| self.relay_ledger.home_dir().to_path_buf());

        if swarm_root == relay_root
            || swarm_root.starts_with(&relay_root)
            || relay_root.starts_with(&swarm_root)
        {
            return Ok(false);
        }

        let swarm_events = self.swarm_ledger.all_events()?;
        let relay_events = self.relay_ledger.all_events()?;

        let swarm_saw_relay = swarm_events.iter().any(|e| {
            e.data
                .get("side")
                .and_then(Value::as_str)
                .is_some_and(|s| s == "relay")
        });
        let relay_saw_swarm = relay_events.iter().any(|e| {
            e.data
                .get("side")
                .and_then(Value::as_str)
                .is_some_and(|s| s == "swarm")
        });

        Ok(!swarm_saw_relay && !relay_saw_swarm)
    }

    /// Runs all blocks (3 blocks in standard E2) and applies the E2 decision rule.
    pub fn run_blocks(
        &mut self,
        schedules: &[TwoSidesBlockSchedule],
    ) -> Result<TwoSidesRaceReport> {
        if schedules.is_empty() {
            return Err(BenchError::InvalidJob(
                "TwoSidesRace requires at least one block".to_string(),
            ));
        }

        let mut rng = SplitMix64::new(self.cfg.seed);
        let mut blocks = Vec::with_capacity(schedules.len());
        let mut swarm_totals = SideTotals::default();
        let mut relay_totals = SideTotals::default();
        let mut swarm_mechs: BTreeSet<String> = BTreeSet::new();
        let mut relay_mechs: BTreeSet<String> = BTreeSet::new();
        let mut swarm_wins = 0usize;
        let mut relay_wins = 0usize;
        let mut ties = 0usize;

        for (block_idx, sched) in schedules.iter().enumerate() {
            let starting_side = if block_idx % 2 == 0 {
                RaceSide::Swarm
            } else {
                RaceSide::Relay
            };

            let mut swarm_score = self.cfg.champion_score;
            let mut relay_score = self.cfg.champion_score;
            let mut swarm_jobs = 0usize;
            let mut swarm_unused = 0usize;
            let mut swarm_quota = 0.0;
            let mut relay_jobs = 0usize;
            let mut relay_unused = 0usize;
            let mut relay_quota = 0.0;

            let total_slots = sched.slots_per_side * 2;
            let mut slots = Vec::with_capacity(total_slots);
            let mut swarm_cursor = 0usize;
            let mut relay_cursor = 0usize;

            let mut expected_owner = starting_side;
            for slot_index in 0..total_slots {
                let owner = expected_owner;
                expected_owner = owner.other();

                let work = match owner {
                    RaceSide::Swarm => {
                        let w = sched.swarm_slots.get(swarm_cursor).cloned().unwrap_or(
                            SlotWork::IdleNullRun {
                                card_hours: 0.25,
                                quota_pct: 0.0,
                            },
                        );
                        swarm_cursor += 1;
                        w
                    }
                    RaceSide::Relay => {
                        let w = sched.relay_slots.get(relay_cursor).cloned().unwrap_or(
                            SlotWork::IdleNullRun {
                                card_hours: 0.25,
                                quota_pct: 0.0,
                            },
                        );
                        relay_cursor += 1;
                        w
                    }
                };

                let (is_null_run, cand_label, accepted_gain, card_hours, quota_pct) = match work {
                    SlotWork::IdleNullRun {
                        card_hours,
                        quota_pct,
                    } => {
                        match owner {
                            RaceSide::Swarm => {
                                swarm_jobs += 1;
                                swarm_unused += 1;
                                swarm_quota += quota_pct;
                                swarm_totals.card_jobs += 1;
                                swarm_totals.unused_slots += 1;
                                swarm_totals.card_hours += card_hours;
                                swarm_totals.quota_pct += quota_pct;
                                self.swarm_ledger.append(
                                    "control.changed",
                                    "bench",
                                    json!({
                                        "control": format!("e2_slot:b{block_idx}:s{slot_index}"),
                                        "side": "swarm",
                                        "kind": "null_run",
                                        "unused": true,
                                    }),
                                )?;
                            }
                            RaceSide::Relay => {
                                relay_jobs += 1;
                                relay_unused += 1;
                                relay_quota += quota_pct;
                                relay_totals.card_jobs += 1;
                                relay_totals.unused_slots += 1;
                                relay_totals.card_hours += card_hours;
                                relay_totals.quota_pct += quota_pct;
                                self.relay_ledger.append(
                                    "control.changed",
                                    "bench",
                                    json!({
                                        "control": format!("e2_slot:b{block_idx}:s{slot_index}"),
                                        "side": "relay",
                                        "kind": "null_run",
                                        "unused": true,
                                    }),
                                )?;
                            }
                        }
                        (true, None, 0.0, card_hours, quota_pct)
                    }
                    SlotWork::MeasureCandidate {
                        candidate_label,
                        true_gain,
                        accepted,
                        card_hours,
                        quota_pct,
                        mechanism,
                    } => {
                        let gain = if accepted && true_gain > 0.0 {
                            true_gain
                        } else {
                            0.0
                        };
                        match owner {
                            RaceSide::Swarm => {
                                swarm_jobs += 1;
                                swarm_quota += quota_pct;
                                swarm_score += gain;
                                swarm_totals.card_jobs += 1;
                                swarm_totals.card_hours += card_hours;
                                swarm_totals.quota_pct += quota_pct;
                                swarm_totals.confirmed_gain += gain;
                                if accepted {
                                    if let Some(ref m) = mechanism {
                                        swarm_mechs.insert(m.clone());
                                    }
                                }
                                self.swarm_ledger.append(
                                    "control.changed",
                                    "bench",
                                    json!({
                                        "control": format!("e2_slot:b{block_idx}:s{slot_index}"),
                                        "side": "swarm",
                                        "kind": "candidate",
                                        "label": candidate_label,
                                        "accepted": accepted,
                                        "gain": gain,
                                    }),
                                )?;
                            }
                            RaceSide::Relay => {
                                relay_jobs += 1;
                                relay_quota += quota_pct;
                                relay_score += gain;
                                relay_totals.card_jobs += 1;
                                relay_totals.card_hours += card_hours;
                                relay_totals.quota_pct += quota_pct;
                                relay_totals.confirmed_gain += gain;
                                if accepted {
                                    if let Some(ref m) = mechanism {
                                        relay_mechs.insert(m.clone());
                                    }
                                }
                                self.relay_ledger.append(
                                    "control.changed",
                                    "bench",
                                    json!({
                                        "control": format!("e2_slot:b{block_idx}:s{slot_index}"),
                                        "side": "relay",
                                        "kind": "candidate",
                                        "label": candidate_label,
                                        "accepted": accepted,
                                        "gain": gain,
                                    }),
                                )?;
                            }
                        }
                        (false, Some(candidate_label), gain, card_hours, quota_pct)
                    }
                };

                slots.push(SlotRecord {
                    slot_index,
                    owner,
                    is_null_run,
                    candidate_label: cand_label,
                    accepted_gain,
                    card_hours,
                    quota_pct,
                });
            }

            let strict_alternation_verified = verify_strict_alternation(&slots);

            // Final block race of swarm tree vs relay tree for up to 8 jobs via pure `hx_judge::judge`!
            let (race_jobs, race_outcome, race_mean, race_se, winner) = run_final_block_race(
                block_idx,
                swarm_score,
                relay_score,
                self.cfg.job_error,
                self.cfg.smallest_gain,
                &sched.race_job_noise,
                &mut rng,
            );

            match winner {
                BlockRaceWinner::SwarmWin => swarm_wins += 1,
                BlockRaceWinner::RelayWin => relay_wins += 1,
                BlockRaceWinner::Tie => ties += 1,
            }

            blocks.push(TwoSidesBlockReport {
                block_index: block_idx,
                starting_side,
                slots,
                strict_alternation_verified,
                swarm_tree_score: swarm_score,
                relay_tree_score: relay_score,
                swarm_card_jobs: swarm_jobs,
                swarm_unused_slots: swarm_unused,
                swarm_quota_pct: swarm_quota,
                relay_card_jobs: relay_jobs,
                relay_unused_slots: relay_unused,
                relay_quota_pct: relay_quota,
                final_race_jobs: race_jobs,
                final_race_outcome: race_outcome,
                final_race_mean: race_mean,
                final_race_se: race_se,
                winner,
            });
        }

        swarm_totals.distinct_mechanisms = swarm_mechs.len();
        relay_totals.distinct_mechanisms = relay_mechs.len();

        // E2 decision rule (`docs/experiments.md`):
        // Swarm must win at least 2 blocks and lose none; otherwise relay becomes default.
        let (default_mode, decision_reason) = if swarm_wins >= 2 && relay_wins == 0 {
            (
                DefaultMode::Swarm,
                format!(
                    "swarm won {swarm_wins}/{} blocks with 0 losses ({ties} ties): swarm is default",
                    blocks.len()
                ),
            )
        } else {
            (
                DefaultMode::Relay,
                format!(
                    "swarm won {swarm_wins}/{} blocks, lost {relay_wins}, tied {ties} (needs >=2 wins and 0 losses): relay is default",
                    blocks.len()
                ),
            )
        };

        let ledgers_isolated = self.verify_isolation()?;
        let strict_alternation_all_blocks = blocks.iter().all(|b| b.strict_alternation_verified);

        Ok(TwoSidesRaceReport {
            champion_commit: self.cfg.champion_commit.clone(),
            champion_score: self.cfg.champion_score,
            control_family: self.cfg.control_family.clone(),
            seed: self.cfg.seed,
            swarm_ledger_dir: self.swarm_ledger.home_dir().to_path_buf(),
            relay_ledger_dir: self.relay_ledger.home_dir().to_path_buf(),
            ledgers_isolated,
            strict_alternation_all_blocks,
            blocks,
            swarm_wins,
            relay_wins,
            ties,
            swarm_totals,
            relay_totals,
            default_mode,
            decision_reason,
        })
    }
}

fn seed_side_champion(ledger: &mut Ledger, cfg: &TwoSidesRaceConfig, side: RaceSide) -> Result<()> {
    ledger.append(
        "artifact.built",
        "bench",
        json!({
            "hash": cfg.champion_artifact,
            "commit": cfg.champion_commit,
            "use": "base",
            "toolchain": "e2-champion",
            "flags": "release",
        }),
    )?;
    ledger.append(
        "base.changed",
        "bench",
        json!({
            "id": "b1",
            "commit": cfg.champion_commit,
            "artifact": cfg.champion_artifact,
            "origin": "ours",
            "lineage": "main",
            "class": "private",
        }),
    )?;
    ledger.append(
        "control.changed",
        "supervisor",
        json!({
            "control": "e2_side_init",
            "side": side.as_str(),
            "champion_commit": cfg.champion_commit,
        }),
    )?;
    Ok(())
}

fn verify_strict_alternation(slots: &[SlotRecord]) -> bool {
    slots.windows(2).all(|w| w[0].owner != w[1].owner)
}

/// Runs the final block race between `swarm_score` (candidate) and `relay_score` (base/copy)
/// sequentially at looks 2, 4, 8 (max 8 jobs) through the pure `hx_judge::judge` rule.
///
/// - `Outcome::Accepted` => `BlockRaceWinner::SwarmWin`
/// - `Outcome::Worse` (relay >= 2.0 SE above swarm, mirror image of win) => `BlockRaceWinner::RelayWin`
/// - anything else (`Stopped`, `Level`, `Unresolved`) => `BlockRaceWinner::Tie`
fn run_final_block_race(
    block_idx: usize,
    swarm_score: f64,
    relay_score: f64,
    job_error: f64,
    smallest_gain: f64,
    explicit_noise: &[f64],
    rng: &mut SplitMix64,
) -> (usize, Outcome, Option<f64>, Option<f64>, BlockRaceWinner) {
    let plan = VerdictPlan {
        looks: vec![2, 4, 8],
        accept_se: 2.0,
        worse_se: 2.0,
        job_error,
        job_error_source: JobErrorSource::History,
        smallest_gain,
        null_jobs: 20,
        spread_provisional: false,
        blind_spot: None,
        ..VerdictPlan::default_planned()
    };

    let mut trials: Vec<TrialInput> = Vec::new();
    let true_diff = swarm_score - relay_score;

    for job_num in 1..=8usize {
        let job_id = format!("e2-b{block_idx}-j{job_num}");
        let noise = if let Some(&eps) = explicit_noise.get(job_num - 1) {
            eps
        } else if job_error == 0.0 || true_diff.abs() < 1e-12 {
            0.0
        } else {
            // Small bounded zero-mean deterministic perturbation from seeded PRNG.
            let u = (rng.next_u64() as f64) / (u64::MAX as f64);
            (u - 0.5) * 0.2 * job_error
        };

        // 4 rounds per job, 3 arms (base=relay, copy=relay, candidate=swarm).
        let mut idx = 1u32;
        for _round in 0..4 {
            trials.push(TrialInput {
                job_id: job_id.clone(),
                index: idx,
                arm: "base".to_string(),
                role: ArmRole::Base,
                score: relay_score,
                lead_in: false,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: Some("relay-tree".to_string()),
                at: None,
            });
            idx += 1;
            trials.push(TrialInput {
                job_id: job_id.clone(),
                index: idx,
                arm: "copy".to_string(),
                role: ArmRole::Copy,
                score: relay_score,
                lead_in: false,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: Some("relay-tree".to_string()),
                at: None,
            });
            idx += 1;
            trials.push(TrialInput {
                job_id: job_id.clone(),
                index: idx,
                arm: "candidate".to_string(),
                role: ArmRole::Candidate,
                score: relay_score + true_diff + noise,
                lead_in: false,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: Some("swarm-tree".to_string()),
                at: None,
            });
            idx += 1;
        }

        if matches!(job_num, 2 | 4 | 8) {
            let v = judge(&trials, &plan);
            if v.outcome != Outcome::Continue || job_num == 8 {
                let winner = match v.outcome {
                    Outcome::Accepted => BlockRaceWinner::SwarmWin,
                    Outcome::Worse => BlockRaceWinner::RelayWin,
                    _ => BlockRaceWinner::Tie,
                };
                return (job_num, v.outcome, v.mean, v.se, winner);
            }
        }
    }

    (8, Outcome::Unresolved, None, None, BlockRaceWinner::Tie)
}

// ===========================================================================
// M4-04: Keep, Cut, and Set the Default
// ===========================================================================

/// Recorded keep/cut decision for one harness component backed by its experiment ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentDecision {
    pub component: String,
    pub experiment_id: String,
    pub enabled: bool,
    pub decision: String,
    pub justification: String,
}

/// Active harness configuration recorded into the ledger by [`apply_experiment_decisions`] (M4-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessModeConfig {
    pub default_mode: DefaultMode,
    pub routing_best_family: String,
    pub components: BTreeMap<String, ComponentDecision>,
    pub updated_at: DateTime<Utc>,
}

/// Input bundle of concluded/dropped E1..E6 outcomes passed to [`apply_experiment_decisions`].
#[derive(Debug, Clone)]
pub struct ExperimentDecisionInputs {
    pub e1_best_family: String,
    pub e2_default_mode: DefaultMode,
    pub e3_fact_page: ComponentDecision,
    pub e4_multi_family_mixing: ComponentDecision,
    pub e5_pricing_first: ComponentDecision,
    pub e6_stateless_adviser: ComponentDecision,
}

/// Applies the M4 experiment decisions (`M4-04`), recording the default mode (`swarm` or `relay`),
/// E1 routing family, and switching off every component whose experiment did not earn its place.
///
/// Enforces consistency:
/// - If `e2_default_mode == DefaultMode::Relay`, `multi_family_mixing` (E4) MUST be disabled!
pub fn apply_experiment_decisions(
    ledger: &mut Ledger,
    inputs: &ExperimentDecisionInputs,
    by: &str,
) -> Result<HarnessModeConfig> {
    if inputs.e1_best_family.trim().is_empty() {
        return Err(BenchError::InvalidJob(
            "e1_best_family must not be empty".to_string(),
        ));
    }

    let mut components = BTreeMap::new();
    components.insert("fact_page".to_string(), inputs.e3_fact_page.clone());

    // If relay won E2, multi_family_mixing (E4) has no object and MUST be switched off.
    let mut e4 = inputs.e4_multi_family_mixing.clone();
    if inputs.e2_default_mode == DefaultMode::Relay {
        e4.enabled = false;
    }
    components.insert("multi_family_mixing".to_string(), e4);
    components.insert("pricing_first".to_string(), inputs.e5_pricing_first.clone());
    components.insert(
        "stateless_adviser".to_string(),
        inputs.e6_stateless_adviser.clone(),
    );

    let ev = ledger.append(
        "control.changed",
        by,
        json!({
            "control": HARNESS_MODE_CONFIG_KEY,
            "default_mode": inputs.e2_default_mode.as_str(),
            "routing_best_family": inputs.e1_best_family,
            "components": components,
        }),
    )?;

    let updated_at = DateTime::parse_from_rfc3339(&ev.ts)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    Ok(HarnessModeConfig {
        default_mode: inputs.e2_default_mode,
        routing_best_family: inputs.e1_best_family.clone(),
        components,
        updated_at,
    })
}

/// Loads the recorded [`HarnessModeConfig`] from the ledger (`state` table).
pub fn load_harness_mode_config(ledger: &Ledger) -> Result<Option<HarnessModeConfig>> {
    use rusqlite::OptionalExtension;
    let row: Option<(String, String)> = ledger
        .connection()
        .query_row(
            "SELECT value, since FROM state WHERE key = ?1",
            [HARNESS_MODE_CONFIG_KEY],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let Some((raw_val, since_str)) = row else {
        return Ok(None);
    };
    let val: Value = serde_json::from_str(&raw_val)?;
    let mode_s = val
        .get("default_mode")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            BenchError::InvalidJob("missing default_mode in harness_mode_config".into())
        })?;
    let default_mode = match mode_s {
        "swarm" => DefaultMode::Swarm,
        "relay" => DefaultMode::Relay,
        other => {
            return Err(BenchError::InvalidJob(format!(
                "invalid default_mode '{other}'"
            )));
        }
    };
    let routing_best_family = val
        .get("routing_best_family")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let components: BTreeMap<String, ComponentDecision> =
        serde_json::from_value(val.get("components").cloned().unwrap_or_else(|| json!({})))?;
    let updated_at = val
        .get("updated_at")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .or_else(|| DateTime::parse_from_rfc3339(&since_str).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .ok_or_else(|| {
            BenchError::InvalidJob(format!(
                "invalid persisted timestamp '{since_str}' in harness_mode_config"
            ))
        })?;
    Ok(Some(HarnessModeConfig {
        default_mode,
        routing_best_family,
        components,
        updated_at,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn m4_01_equal_arms_claims_no_difference_and_refuses_plan_edit_after_start() {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let mut runner = ExperimentRunner::new();

        let plan = ExperimentPlan {
            id: "E3".to_string(),
            question: "Does a fact page beat clean code only?".to_string(),
            arms: vec!["fact_page".to_string(), "clean_code".to_string()],
            size: 6,
            decision_rule_text: "Difference within 0.05/job claims no_difference".to_string(),
            decision_rule: DecisionRule::DifferenceThreshold {
                arm_a: "fact_page".to_string(),
                arm_b: "clean_code".to_string(),
                min_diff: 0.05,
            },
            seed: 42,
            component: Some("fact_page".to_string()),
        };

        let planned = runner
            .plan_experiment(&mut ledger, plan.clone(), "owner")
            .unwrap();
        let units: Vec<String> = (1..=6).map(|i| format!("q{i}")).collect();
        let assigned = runner
            .start_with_seeded_assignment(&mut ledger, "E3", &units, "supervisor")
            .unwrap();

        assert!(assigned.running_seq > planned.planned_seq);
        assert_eq!(assigned.counts_by_arm["fact_page"], 3);
        assert_eq!(assigned.counts_by_arm["clean_code"], 3);
        assert!(assigned.printed_seed_line.contains("seed=42"));

        // Editing the plan after `running` MUST be refused (Rule 1).
        let mut edited = plan;
        edited.size = 10;
        let err = runner.edit_plan(&mut ledger, edited, "owner").unwrap_err();
        assert!(err.to_string().contains("plan_locked_after_start"));

        // Feed equal accepted gains (plus a non-accepted observation that MUST NOT count per Rule 4).
        for a in &assigned.assignments {
            runner
                .record_observation(
                    "E3",
                    ArmObservation {
                        unit_id: a.unit_id.clone(),
                        arm: a.arm.clone(),
                        outcome: Outcome::Accepted,
                        measured_gain: 0.6,
                        card_jobs: 2,
                        unused_slots: 0,
                        card_hours: 1.0,
                        quota_pct: 5.0,
                        distinct_mechanisms: vec![],
                        adviser_token_share: None,
                        record_id: None,
                    },
                )
                .unwrap();
        }
        // Unresolved observation with huge measured_gain must contribute 0.0 to confirmed_gain!
        runner
            .record_observation(
                "E3",
                ArmObservation {
                    unit_id: "q-noise".to_string(),
                    arm: "fact_page".to_string(),
                    outcome: Outcome::Unresolved,
                    measured_gain: 99.0,
                    card_jobs: 0,
                    unused_slots: 1,
                    card_hours: 0.5,
                    quota_pct: 1.0,
                    distinct_mechanisms: vec![],
                    adviser_token_share: None,
                    record_id: None,
                },
            )
            .unwrap();

        let report = runner
            .conclude_experiment(&mut ledger, "E3", "supervisor")
            .unwrap();
        assert_eq!(report.decision, "no_difference");
        assert!(!report.decision_supported);

        let audit = verify_experiment_audit(&ledger, "E3").unwrap();
        assert!(audit.plan_before_first_activity);
        assert!(audit.plan_immutable_after_running);
        assert_eq!(audit.state, ExperimentState::Ended);
    }

    #[test]
    fn m4_03_two_sides_equal_sides_tie_and_relay_becomes_default() {
        let tmp = TempDir::new().unwrap();
        let cfg = TwoSidesRaceConfig {
            swarm_home: tmp.path().join("swarm"),
            relay_home: tmp.path().join("relay"),
            champion_commit: "a".repeat(40),
            champion_artifact: "b".repeat(64),
            champion_score: 1500.0,
            control_family: "claude".to_string(),
            job_error: 0.25,
            smallest_gain: 0.3,
            seed: 2026,
        };

        let mut race = TwoSidesRace::open(cfg).unwrap();
        let equal_block = TwoSidesBlockSchedule {
            slots_per_side: 2,
            swarm_slots: vec![
                SlotWork::MeasureCandidate {
                    candidate_label: "s1".to_string(),
                    true_gain: 0.5,
                    accepted: true,
                    card_hours: 1.0,
                    quota_pct: 4.0,
                    mechanism: Some("m1".to_string()),
                },
                SlotWork::IdleNullRun {
                    card_hours: 0.5,
                    quota_pct: 0.0,
                },
            ],
            relay_slots: vec![
                SlotWork::MeasureCandidate {
                    candidate_label: "r1".to_string(),
                    true_gain: 0.5,
                    accepted: true,
                    card_hours: 1.0,
                    quota_pct: 2.0,
                    mechanism: Some("m1".to_string()),
                },
                SlotWork::IdleNullRun {
                    card_hours: 0.5,
                    quota_pct: 0.0,
                },
            ],
            race_job_noise: vec![],
        };

        let report = race
            .run_blocks(&[equal_block.clone(), equal_block.clone(), equal_block])
            .unwrap();
        assert!(report.ledgers_isolated);
        assert!(report.strict_alternation_all_blocks);
        assert_eq!(report.swarm_wins, 0);
        assert_eq!(report.relay_wins, 0);
        assert_eq!(report.ties, 3);
        assert_eq!(report.swarm_totals.unused_slots, 3);
        assert_eq!(report.relay_totals.unused_slots, 3);
        assert_eq!(report.default_mode, DefaultMode::Relay);
    }
}
