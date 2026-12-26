//! M5 `blocks` job protocol, seeded slot draw, historical null blocks, fixed-reference
//! tripwire & 7-day audit, rung-ladder relation manager (`unproven -> proven -> stale`),
//! rung replacement rule, and `hx goal show` forecast guard
//! (`docs/spec/11-goals-and-judges.md` §5.1, §8, §10, §11.6, §12, §14.3,
//! `docs/spec/09-owner-controls.md` §10.2, M5-16, M5-17, M5-T18, M5-T21).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use hx_core::{
    close_charter, done_standing, load_charter, sha256_hex, verdict_permission_check, ActionMode,
    CharterState, DoneEvidence, EvidenceOrigin, JudgeKind, Ledger, MetricRung, VerdictAction,
    VerdictMarks,
};
use hx_judge::{
    fit_relation_with_min_points, judge, resample_null_diffs, ArmRole, NullResampleConfig,
    NullResampleReport, Outcome, ReduceKind, RelationFit, RelationPoint, RelationState,
    TripwireSpec, Verdict, VerdictPlan, DEFAULT_RELATION_MIN_POINTS,
};

use crate::actuator::{
    compute_block_hash, record_action_prediction, record_observation, stage_action,
    ActionPrediction, ActuatorBackend, ImportedHistory, StageActionRequest,
};
use crate::error::{ReleaseError, Result};

/// Fixed 24-hour horizon in seconds for `follows_24h` (`packs/toy-world`).
pub const HORIZON_24H_S: i64 = 86_400;

/// Fixed 7-day horizon in seconds for `unsubscribes_7d` and `net_subscribers_7d` (`packs/toy-world`).
pub const HORIZON_7D_S: i64 = 604_800;

/// One slot assignment within a 3-slot `blocks` job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockSlotAssignment {
    pub slot: u64,
    pub arm: char,
    pub role: ArmRole,
}

/// Deterministic seeded draw assigning 3 consecutive slots to `Base`, `Copy`, and `Candidate`
/// alternated in time (`docs/spec/11-goals-and-judges.md` §5.1, M5-16, M5-T20).
///
/// The permutation of `(Base, Copy, Candidate)` for block `block_index` is chosen deterministically
/// from `SHA-256("hx-blocks-slot-draw|{seed}|{block_index}")` across all 6 balanced permutations
/// so arms alternate across time and never bunch candidate slots together.
pub fn draw_block_slots(seed: u64, block_index: u64, first_slot: u64) -> [BlockSlotAssignment; 3] {
    const PERMS: [[(char, ArmRole); 3]; 6] = [
        [
            ('a', ArmRole::Base),
            ('b', ArmRole::Copy),
            ('c', ArmRole::Candidate),
        ],
        [
            ('a', ArmRole::Base),
            ('c', ArmRole::Candidate),
            ('b', ArmRole::Copy),
        ],
        [
            ('b', ArmRole::Copy),
            ('a', ArmRole::Base),
            ('c', ArmRole::Candidate),
        ],
        [
            ('b', ArmRole::Copy),
            ('c', ArmRole::Candidate),
            ('a', ArmRole::Base),
        ],
        [
            ('c', ArmRole::Candidate),
            ('a', ArmRole::Base),
            ('b', ArmRole::Copy),
        ],
        [
            ('c', ArmRole::Candidate),
            ('b', ArmRole::Copy),
            ('a', ArmRole::Base),
        ],
    ];

    let key = format!("hx-blocks-slot-draw|{seed}|{block_index}");
    let digest = sha256_hex(key.as_bytes());
    let head_u64 = u64::from_str_radix(&digest[..16], 16).unwrap_or(0);
    // Offset by block_index so consecutive blocks rotate through permutations cleanly while staying seeded.
    let perm_idx = ((head_u64.wrapping_add(block_index)) % 6) as usize;
    let chosen = PERMS[perm_idx];

    [
        BlockSlotAssignment {
            slot: first_slot,
            arm: chosen[0].0,
            role: chosen[0].1,
        },
        BlockSlotAssignment {
            slot: first_slot + 1,
            arm: chosen[1].0,
            role: chosen[1].1,
        },
        BlockSlotAssignment {
            slot: first_slot + 2,
            arm: chosen[2].0,
            role: chosen[2].1,
        },
    ]
}

/// Verifies that a recorded slot assignment matches `draw_block_slots(seed, block_index, first_slot)`.
pub fn verify_block_slots_match_seed(
    seed: u64,
    block_index: u64,
    first_slot: u64,
    observed: &[BlockSlotAssignment],
) -> bool {
    let expected = draw_block_slots(seed, block_index, first_slot);
    observed == expected.as_slice()
}

/// Summary of one historical null block computed from imported past posts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NullBlockSummary {
    pub block_index: u64,
    pub post_ids: [String; 3],
    pub base_value: f64,
    pub copy_value: f64,
    pub third_value: f64,
    /// `c_j = copy_value - base_value`
    pub c: f64,
    /// `d_j = third_value - (base_value + copy_value) / 2`
    pub d: f64,
}

/// Complete null-block history derived from imported historical posts (Spec 11 §14.3 step 3, M5-16).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoricalNullBlocks {
    pub seed: u64,
    pub deciding_metric: String,
    pub blocks: Vec<NullBlockSummary>,
    pub null_diffs: Vec<f64>,
    pub tripwire_reference: Option<f64>,
    pub tripwire_null_sd: Option<f64>,
}

/// Groups imported historical posts (e.g. `packs/toy-world/history/past_posts.json`) into
/// seeded 3-post null blocks for J-01 and null error-bar estimation (Spec 11 §14.3 step 3).
pub fn compute_null_blocks_from_history(
    history: &ImportedHistory,
    seed: u64,
    deciding_metric: &str,
    tripwire_metric: Option<&str>,
) -> Result<HistoricalNullBlocks> {
    let mut usable: Vec<(String, f64)> = Vec::new();
    let mut tripwire_vals: Vec<f64> = Vec::new();

    for post in &history.posts {
        if let Some(r) = post.readings.iter().find(|r| r.metric == deciding_metric) {
            if r.value.is_finite() {
                usable.push((post.id.clone(), r.value));
            }
        }
        if let Some(tw_m) = tripwire_metric {
            if let Some(r) = post.readings.iter().find(|r| r.metric == tw_m) {
                if r.value.is_finite() {
                    tripwire_vals.push(r.value);
                }
            }
        }
    }

    let n_blocks = usable.len() / 3;
    if n_blocks == 0 {
        return Err(ReleaseError::InvalidInput(format!(
            "need at least 3 historical posts with metric '{deciding_metric}' to form a null block, found {}",
            usable.len()
        )));
    }

    let mut blocks = Vec::with_capacity(n_blocks);
    let mut null_diffs = Vec::with_capacity(n_blocks);

    for b in 0..n_blocks {
        let slice = &usable[b * 3..(b + 1) * 3];
        let draw = draw_block_slots(seed, b as u64, (b * 3) as u64);
        let mut base_val = 0.0;
        let mut copy_val = 0.0;
        let mut third_val = 0.0;
        for (idx, assign) in draw.iter().enumerate() {
            let val = slice[idx].1;
            match assign.role {
                ArmRole::Base => base_val = val,
                ArmRole::Copy => copy_val = val,
                ArmRole::Candidate => third_val = val,
                _ => {}
            }
        }
        let c = copy_val - base_val;
        let d = third_val - 0.5 * (base_val + copy_val);
        null_diffs.push(c);
        blocks.push(NullBlockSummary {
            block_index: b as u64,
            post_ids: [slice[0].0.clone(), slice[1].0.clone(), slice[2].0.clone()],
            base_value: base_val,
            copy_value: copy_val,
            third_value: third_val,
            c,
            d,
        });
    }

    let tripwire_reference = if tripwire_vals.is_empty() {
        None
    } else {
        Some(tripwire_vals.iter().sum::<f64>() / (tripwire_vals.len() as f64))
    };
    let tripwire_null_sd = if tripwire_vals.len() >= 2 {
        let m = tripwire_reference.unwrap();
        let var = tripwire_vals.iter().map(|v| (v - m).powi(2)).sum::<f64>()
            / ((tripwire_vals.len() - 1) as f64);
        Some(var.sqrt())
    } else {
        None
    };

    Ok(HistoricalNullBlocks {
        seed,
        deciding_metric: deciding_metric.to_string(),
        blocks,
        null_diffs,
        tripwire_reference,
        tripwire_null_sd,
    })
}

/// Runs the J-01 null test over historical null blocks using `hx_judge::resample_null_diffs`
/// (passes when <= 7% of 1,000 resampled worthless candidates are `accepted`).
pub fn run_j01_null_blocks_test(
    null_diffs: &[f64],
    planned_job_error: f64,
    smallest_gain: f64,
    seed: u64,
) -> std::result::Result<NullResampleReport, hx_judge::JudgeError> {
    let cfg = NullResampleConfig {
        seed,
        candidates: 1_000,
        max_accepted_share: 0.07,
        planned_per_job_spread: planned_job_error,
        planned_per_round_spread: planned_job_error,
        smallest_gain,
        looks: vec![2, 4, 8],
        accept_se: 2.0,
        worse_se: 2.0,
    };
    resample_null_diffs(null_diffs, &cfg)
}

/// One staged slot inside a [`StagedBlock`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StagedBlockSlot {
    pub action_id: String,
    pub slot: u64,
    pub arm: char,
    pub role: ArmRole,
    pub artifact_hash: String,
    pub payload_hash: String,
    pub payload_dir: PathBuf,
    pub local_value: f64,
    pub predicted_mean: f64,
    pub predicted_error: f64,
}

/// A staged 3-slot `blocks` job ready for `hx approve --block <block-hash>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StagedBlock {
    pub job_id: String,
    pub series_id: String,
    pub goal_id: String,
    pub seed: u64,
    pub block_index: u64,
    pub first_slot: u64,
    pub block_hash: String,
    pub slots: Vec<StagedBlockSlot>,
}

impl StagedBlock {
    pub fn action_ids(&self) -> Vec<String> {
        self.slots.iter().map(|s| s.action_id.clone()).collect()
    }

    pub fn ordered_payload_hashes(&self) -> Vec<String> {
        self.slots.iter().map(|s| s.payload_hash.clone()).collect()
    }
}

/// Parameters for staging a 3-slot `blocks` job (`prepare_and_stage_block`).
#[derive(Debug, Clone)]
pub struct StageBlockRequest {
    pub series_id: String,
    pub job_id: String,
    pub goal_id: String,
    pub action_id_prefix: String,
    pub action_type: String,
    pub mode: ActionMode,
    pub commit_hash: String,
    pub base_artifact_dir: PathBuf,
    pub base_artifact_hash: String,
    pub candidate_artifact_dir: PathBuf,
    pub candidate_artifact_hash: String,
    pub payload_root_dir: PathBuf,
    pub seed: u64,
    pub block_index: u64,
    pub first_slot: u64,
    pub leading_metric: String,
    pub local_metric: String,
    /// Optional current relation fit used to generate pre-send predictions `(y_hat, hw)`.
    pub current_relation: Option<RelationFit>,
    /// Fallback prediction error when relation is not yet fitted.
    pub default_prediction_error: f64,
    pub now: DateTime<Utc>,
}

/// Prepares all 3 slot payloads for a `blocks` job using `draw_block_slots`, stages each action,
/// records a pre-send `prediction.recorded` for each slot, creates `job.created`, and computes
/// the deterministic `block_hash` (`hx approve --block <block-hash>`, M5-16).
pub fn prepare_and_stage_block(
    ledger: &mut Ledger,
    backend: &dyn ActuatorBackend,
    req: &StageBlockRequest,
) -> Result<StagedBlock> {
    let draw = draw_block_slots(req.seed, req.block_index, req.first_slot);

    let mut prepared: Vec<(BlockSlotAssignment, PathBuf, String, String, f64)> =
        Vec::with_capacity(3);
    for assign in &draw {
        let (art_dir, art_hash) = match assign.role {
            ArmRole::Base | ArmRole::Copy => (&req.base_artifact_dir, &req.base_artifact_hash),
            ArmRole::Candidate => (&req.candidate_artifact_dir, &req.candidate_artifact_hash),
            _ => (&req.base_artifact_dir, &req.base_artifact_hash),
        };
        let slot_dir = req
            .payload_root_dir
            .join(format!("{}-slot-{}", req.job_id, assign.slot));
        let prep = backend.act_prepare(art_dir, &req.action_type, assign.slot, &slot_dir)?;
        let local_val = extract_predicted_follows_from_payload(&slot_dir).unwrap_or(0.0);
        prepared.push((
            *assign,
            slot_dir,
            art_hash.clone(),
            prep.payload_hash,
            local_val,
        ));
    }

    let ordered_hashes: Vec<String> = prepared.iter().map(|p| p.3.clone()).collect();
    let block_hash = compute_block_hash(&ordered_hashes);

    // Record `job.created` with seeded order & arm map.
    let order_json: Vec<Value> = draw
        .iter()
        .map(|a| {
            json!({
                "slot": a.slot,
                "arm": a.arm.to_string(),
                "role": arm_role_str(a.role),
            })
        })
        .collect();
    ledger.append(
        "job.created",
        "bench",
        json!({
            "id": req.job_id,
            "series": req.series_id,
            "state": "ready",
            "priority": 100,
            "commit": req.commit_hash,
            "arms": {"a": "base", "b": "copy", "c": "candidate"},
            "order": {
                "seed": req.seed,
                "block_index": req.block_index,
                "first_slot": req.first_slot,
                "block_hash": block_hash,
                "slots": order_json,
            },
        }),
    )?;

    let mut slots = Vec::with_capacity(3);
    for (idx, (assign, slot_dir, art_hash, payload_hash, local_val)) in
        prepared.into_iter().enumerate()
    {
        let action_id = format!("{}-s{}", req.action_id_prefix, assign.slot);
        let (pred_mean, pred_err, relation_fitted) = match &req.current_relation {
            Some(fit) if fit.points >= 4 && fit.sxx > 0.0 && fit.residual > 0.0 => {
                let (y_hat, hw) = fit.predict_interval_90(local_val);
                (y_hat, hw.max(1e-3), true)
            }
            _ => (local_val, req.default_prediction_error.max(1e-3), false),
        };

        stage_action(
            ledger,
            "release",
            &StageActionRequest {
                id: action_id.clone(),
                goal: req.goal_id.clone(),
                action_type: req.action_type.clone(),
                mode: Some(req.mode),
                payload_hash: payload_hash.clone(),
                job: Some(req.job_id.clone()),
                slot: Some(assign.slot as i64),
                block_hash: Some(block_hash.clone()),
                canary: false,
                canary_guard: None,
            },
        )?;

        // Spec 11 §10.2 & Guard 6: store prediction BEFORE sending!
        record_action_prediction(
            ledger,
            "bench",
            &ActionPrediction {
                action_id: action_id.clone(),
                payload_hash: payload_hash.clone(),
                goal: req.goal_id.clone(),
                metric: req.leading_metric.clone(),
                local_metric: Some(req.local_metric.clone()),
                local_value: Some(local_val),
                predicted_mean: pred_mean,
                predicted_error: pred_err,
                predicted_at: req.now,
                relation_fitted,
            },
        )?;

        slots.push(StagedBlockSlot {
            action_id,
            slot: assign.slot,
            arm: assign.arm,
            role: assign.role,
            artifact_hash: art_hash,
            payload_hash,
            payload_dir: slot_dir,
            local_value: local_val,
            predicted_mean: pred_mean,
            predicted_error: pred_err,
        });
        let _ = idx;
    }

    Ok(StagedBlock {
        job_id: req.job_id.clone(),
        series_id: req.series_id.clone(),
        goal_id: req.goal_id.clone(),
        seed: req.seed,
        block_index: req.block_index,
        first_slot: req.first_slot,
        block_hash,
        slots,
    })
}

fn extract_predicted_follows_from_payload(payload_dir: &Path) -> Option<f64> {
    let meta_path = payload_dir.join("meta.json");
    let raw = fs::read_to_string(meta_path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.get("predicted_follows")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
}

fn arm_role_str(role: ArmRole) -> &'static str {
    match role {
        ArmRole::Base => "base",
        ArmRole::Copy => "copy",
        ArmRole::Candidate => "candidate",
        ArmRole::Ceiling => "ceiling",
        ArmRole::Trace => "trace",
        ArmRole::Panel => "panel",
        ArmRole::HalfA => "half_a",
        ArmRole::HalfB => "half_b",
    }
}

/// Collected readings for a completed 3-slot block (24h deciding metric + optional 7d tripwire/audit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompletedBlockReadings {
    pub job_id: String,
    pub follows_24h_by_role: BTreeMap<String, f64>,
    pub unsubscribes_7d_candidate: Option<f64>,
    pub net_subscribers_7d_base: Option<f64>,
    pub net_subscribers_7d_copy: Option<f64>,
    pub net_subscribers_7d_candidate: Option<f64>,
}

/// Collects fixed-horizon 24h (and 7d, when available) readings for a sent [`StagedBlock`],
/// records `observation.recorded` (`by: "watcher"`) and `trial.recorded` (`by: "bench"`),
/// and transitions the block's job to `done`.
#[allow(clippy::too_many_arguments)]
pub fn collect_block_readings_and_trials(
    ledger: &mut Ledger,
    backend: &dyn ActuatorBackend,
    block: &StagedBlock,
    outside_ids_by_action: &BTreeMap<String, String>,
    sent_at_by_action: &BTreeMap<String, DateTime<Utc>>,
    expected_horizons: &BTreeMap<String, i64>,
    deciding_metric: &str,
    tripwire_metric: Option<&str>,
    audit_metric: Option<&str>,
    obs_id_prefix: &str,
    trial_id_prefix: &str,
) -> Result<CompletedBlockReadings> {
    let mut follows_by_role = BTreeMap::new();
    let mut unsub_cand = None;
    let mut net_base = None;
    let mut net_copy = None;
    let mut net_cand = None;
    let mut obs_seq = 1usize;

    for (idx, slot) in block.slots.iter().enumerate() {
        let outside_id = outside_ids_by_action.get(&slot.action_id).ok_or_else(|| {
            ReleaseError::InvalidInput(format!(
                "missing outside_id for block slot action '{}'",
                slot.action_id
            ))
        })?;
        let sent_at = sent_at_by_action.get(&slot.action_id).copied();

        let readings = backend.observe_read(None, Some(outside_id))?;

        let deciding_reading = readings
            .iter()
            .find(|r| r.metric == deciding_metric)
            .ok_or_else(|| {
                ReleaseError::InvalidInput(format!(
                    "fixed-horizon reading '{deciding_metric}' not yet available for outside action '{outside_id}'"
                ))
            })?;

        let obs_id = format!("{obs_id_prefix}-{}-{obs_seq}", block.job_id);
        obs_seq += 1;
        record_observation(
            ledger,
            "watcher",
            &obs_id,
            deciding_reading,
            "interface",
            expected_horizons,
            sent_at,
            None,
        )?;

        let role_s = arm_role_str(slot.role);
        follows_by_role.insert(role_s.to_string(), deciding_reading.value);

        // Record trial for the deciding metric (`follows_24h`).
        let trial_id = format!("{trial_id_prefix}-{}-{}", block.job_id, idx + 1);
        ledger.append(
            "trial.recorded",
            "bench",
            json!({
                "id": trial_id,
                "job": block.job_id,
                "index": (idx + 1) as i64,
                "arm": slot.arm.to_string(),
                "role": role_s,
                "artifact": slot.artifact_hash,
                "lead_in": false,
                "score": deciding_reading.value,
                "slot": slot.slot as i64,
                "action": slot.action_id,
            }),
        )?;

        // Optional 7d tripwire metric (`unsubscribes_7d`).
        if let Some(tw_m) = tripwire_metric {
            if let Some(r) = readings.iter().find(|r| r.metric == tw_m) {
                let oid = format!("{obs_id_prefix}-{}-{obs_seq}", block.job_id);
                obs_seq += 1;
                record_observation(
                    ledger,
                    "watcher",
                    &oid,
                    r,
                    "interface",
                    expected_horizons,
                    sent_at,
                    None,
                )?;
                if slot.role == ArmRole::Candidate {
                    unsub_cand = Some(r.value);
                }
            }
        }

        // Optional 7d audit metric (`net_subscribers_7d`).
        if let Some(aud_m) = audit_metric {
            if let Some(r) = readings.iter().find(|r| r.metric == aud_m) {
                let oid = format!("{obs_id_prefix}-{}-{obs_seq}", block.job_id);
                obs_seq += 1;
                record_observation(
                    ledger,
                    "watcher",
                    &oid,
                    r,
                    "interface",
                    expected_horizons,
                    sent_at,
                    None,
                )?;
                match slot.role {
                    ArmRole::Base => net_base = Some(r.value),
                    ArmRole::Copy => net_copy = Some(r.value),
                    ArmRole::Candidate => net_cand = Some(r.value),
                    _ => {}
                }
            }
        }
    }

    ledger.append(
        "job.changed",
        "bench",
        json!({
            "id": block.job_id,
            "state": "done",
        }),
    )?;

    Ok(CompletedBlockReadings {
        job_id: block.job_id.clone(),
        follows_24h_by_role: follows_by_role,
        unsubscribes_7d_candidate: unsub_cand,
        net_subscribers_7d_base: net_base,
        net_subscribers_7d_copy: net_copy,
        net_subscribers_7d_candidate: net_cand,
    })
}

/// Runs the pure `hx_judge::judge` verdict rule on a `blocks` series with fixed-reference
/// tripwires and records `verdict.recorded` (`origin: "observed"`, `rung: "leading"`).
#[allow(clippy::too_many_arguments)]
pub fn judge_blocks_series(
    ledger: &mut Ledger,
    verdict_id: &str,
    series_id: &str,
    job_ids: &[String],
    null_diffs: &[f64],
    planned_job_error: f64,
    smallest_gain: f64,
    blind_spot: Option<String>,
    tripwires: Vec<TripwireSpec>,
    judge_lock: &str,
    protocol_version: i64,
) -> Result<Verdict> {
    let trials = ledger.trials_for_jobs(job_ids)?;
    let mut plan =
        VerdictPlan::from_null_history(null_diffs, planned_job_error, smallest_gain, blind_spot);
    plan.reduce = ReduceKind::Arms;
    plan.se_floor = 0.0;
    plan.tripwires = tripwires;
    plan.origin = Some("observed".to_string());
    plan.rung = Some("leading".to_string());

    let verdict = judge(&trials, &plan);
    if let (Some(mean), Some(se)) = (verdict.mean, verdict.se) {
        let mut data = json!({
            "id": verdict_id,
            "series": series_id,
            "outcome": verdict.outcome.as_str(),
            "mean": mean,
            "se": se,
            "jobs": verdict.jobs,
            "plan": verdict.plan,
            "protocol_version": protocol_version,
            "judge_lock": judge_lock,
            "origin": "observed",
            "rung": "leading",
        });
        if let Some(ref tw) = verdict.tripwire {
            data.as_object_mut()
                .unwrap()
                .insert("tripwire".to_string(), json!(tw));
        }
        ledger.append("verdict.recorded", "bench", data)?;
    }

    Ok(verdict)
}

/// Evaluates the 7-day `net_subscribers_7d` audit on completed blocks (Spec 11 §7.1 & §14.3).
///
/// Returns `true` (`"pass"`) iff candidate's mean 7-day net subscribers is at least the pooled
/// control (base + copy) mean across the audited blocks, returning only one bit (`pass`/`fail`).
pub fn evaluate_blocks_audit_7d(blocks: &[CompletedBlockReadings]) -> bool {
    let mut cand_vals = Vec::new();
    let mut ctrl_vals = Vec::new();
    for b in blocks {
        if let (Some(cand), Some(base), Some(copy)) = (
            b.net_subscribers_7d_candidate,
            b.net_subscribers_7d_base,
            b.net_subscribers_7d_copy,
        ) {
            cand_vals.push(cand);
            ctrl_vals.push(0.5 * (base + copy));
        }
    }
    if cand_vals.is_empty() {
        return false;
    }
    let cand_mean = cand_vals.iter().sum::<f64>() / (cand_vals.len() as f64);
    let ctrl_mean = ctrl_vals.iter().sum::<f64>() / (ctrl_vals.len() as f64);
    cand_mean > ctrl_mean
}

/// Configuration for tracking a relation between two metric rungs (Spec 11 §10.2, M5-17).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationConfig {
    pub id_prefix: String,
    pub lineage: String,
    pub evaluator_id: String,
    pub from_metric: String,
    pub to_metric: String,
    pub min_points: usize,
    pub max_age_s: i64,
    pub judge_version: u64,
}

impl Default for RelationConfig {
    fn default() -> Self {
        Self {
            id_prefix: "rel".to_string(),
            lineage: "main".to_string(),
            evaluator_id: "world".to_string(),
            from_metric: "predicted_follows".to_string(),
            to_metric: "follows_24h".to_string(),
            min_points: DEFAULT_RELATION_MIN_POINTS,
            max_age_s: 30 * HORIZON_24H_S,
            judge_version: 1,
        }
    }
}

/// Stored relation snapshot read from the `calibration` table (`kind = 'relation'`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelationRecord {
    pub id: String,
    pub lineage: String,
    pub evaluator_id: String,
    pub from_metric: String,
    pub to_metric: String,
    pub slope: f64,
    pub intercept: f64,
    pub residual: f64,
    pub points: usize,
    pub state: RelationState,
    pub at: String,
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub judge_version: Option<u64>,
}

/// Fits a relation from paired pre-predicted observations (strictly excluding `unexplained`
/// readings and requiring every prediction to have an earlier timestamp/seq than its reading!),
/// records `calibration.recorded` (`kind: "relation"`), and emits `relation_stale` alert if stale.
pub fn update_relation(
    ledger: &mut Ledger,
    cfg: &RelationConfig,
    cal_id: &str,
    points: &[RelationPoint],
    now_s: i64,
) -> Result<RelationFit> {
    let inferred_goal = infer_unique_goal_for_relation(ledger, &cfg.from_metric, &cfg.to_metric)?;
    update_relation_for_goal(ledger, cfg, cal_id, inferred_goal.as_deref(), points, now_s)
}

/// Goal-scoped variant of [`update_relation`] that explicitly binds the persisted relation
/// to `goal_id` (and `cfg.judge_version`) so relations never leak across goals.
pub fn update_relation_for_goal(
    ledger: &mut Ledger,
    cfg: &RelationConfig,
    cal_id: &str,
    goal_id: Option<&str>,
    points: &[RelationPoint],
    now_s: i64,
) -> Result<RelationFit> {
    let fit = fit_relation_with_min_points(
        points,
        cfg.min_points,
        cfg.max_age_s,
        now_s,
        cfg.judge_version,
    );

    let prev_state = match goal_id {
        Some(g) => latest_relation_for_goal(
            ledger,
            g,
            &cfg.lineage,
            &cfg.evaluator_id,
            &cfg.from_metric,
            &cfg.to_metric,
        )?
        .map(|r| r.state),
        None => latest_relation(
            ledger,
            &cfg.lineage,
            &cfg.evaluator_id,
            &cfg.from_metric,
            &cfg.to_metric,
        )?
        .map(|r| r.state),
    };

    // SQLite `calibration.error` requires `error > 0`.
    let stored_error = if fit.residual.is_finite() && fit.residual > 0.0 {
        fit.residual
    } else {
        1e-6
    };

    let mut cond_map = serde_json::Map::new();
    cond_map.insert("judge_version".to_string(), json!(cfg.judge_version));
    if let Some(g) = goal_id {
        cond_map.insert("goal".to_string(), json!(g));
    }

    let mut data = json!({
        "id": cal_id,
        "lineage": cfg.lineage,
        "evaluator_id": cfg.evaluator_id,
        "local_mean": fit.x_mean,
        "official_mean": fit.intercept + fit.slope * fit.x_mean,
        "offset": fit.intercept,
        "error": stored_error,
        "kind": "relation",
        "from_metric": cfg.from_metric,
        "to_metric": cfg.to_metric,
        "slope": fit.slope,
        "intercept": fit.intercept,
        "residual": fit.residual,
        "points": fit.points as i64,
        "state": fit.state.as_str(),
        "judge_version": cfg.judge_version,
        "conditions": Value::Object(cond_map),
    });
    if let (Some(obj), Some(g)) = (data.as_object_mut(), goal_id) {
        obj.insert("goal".to_string(), json!(g));
    }

    ledger.append("calibration.recorded", "bench", data)?;

    if fit.state == RelationState::Stale && prev_state != Some(RelationState::Stale) {
        let mut alert_data = json!({
            "code": "relation_stale",
            "calibration": cal_id,
            "from_metric": cfg.from_metric,
            "to_metric": cfg.to_metric,
            "reason": fit.stale_reason.as_deref().unwrap_or("relation became stale"),
        });
        if let (Some(obj), Some(g)) = (alert_data.as_object_mut(), goal_id) {
            obj.insert("goal".to_string(), json!(g));
        }
        ledger.append("alert.sent", "bench", alert_data)?;
    }

    Ok(fit)
}

fn infer_unique_goal_for_relation(
    ledger: &Ledger,
    from_metric: &str,
    to_metric: &str,
) -> Result<Option<String>> {
    // First check distinct goals among matching `prediction.recorded` events.
    let mut pred_goals: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for ev in ledger.all_events()? {
        if ev.event_type != "prediction.recorded" {
            continue;
        }
        let metric = ev.data.get("metric").and_then(Value::as_str).unwrap_or("");
        let local_m = ev
            .data
            .get("local_metric")
            .and_then(Value::as_str)
            .unwrap_or("");
        if metric != to_metric || (!local_m.is_empty() && local_m != from_metric) {
            continue;
        }
        if let Some(g) = ev
            .data
            .get("goal")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            pred_goals.insert(g.to_string());
        }
    }
    if pred_goals.len() == 1 {
        return Ok(pred_goals.into_iter().next());
    }
    if pred_goals.len() > 1 {
        return Ok(None);
    }

    // Fallback: if the ledger has exactly one goal row, bind to it.
    let mut stmt = ledger.connection().prepare("SELECT id FROM goal")?;
    let goals: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if goals.len() == 1 {
        return Ok(goals.into_iter().next());
    }
    Ok(None)
}

/// Collects valid `(x, y)` [`RelationPoint`] pairs directly from the ledger by joining
/// `prediction.recorded` events with non-unexplained `observation.recorded` events
/// (enforcing `prediction_seq < observation_seq` and excluding `unexplained = true`, M5-T18/T20).
///
/// Preserves each historical prediction's actual `judge_version` (never overwriting it with the
/// caller's current `judge_version`) so judge upgrades trigger staleness accurately.
pub fn collect_relation_points_from_ledger(
    ledger: &Ledger,
    from_metric: &str,
    to_metric: &str,
    judge_version: u64,
    since_seq: Option<u64>,
) -> Result<Vec<RelationPoint>> {
    collect_relation_points_internal(
        ledger,
        None,
        from_metric,
        to_metric,
        judge_version,
        since_seq,
    )
}

/// Goal-scoped variant of [`collect_relation_points_from_ledger`] that only joins
/// predictions and observations belonging to `goal_id`.
pub fn collect_relation_points_for_goal(
    ledger: &Ledger,
    goal_id: &str,
    from_metric: &str,
    to_metric: &str,
    judge_version: u64,
    since_seq: Option<u64>,
) -> Result<Vec<RelationPoint>> {
    collect_relation_points_internal(
        ledger,
        Some(goal_id),
        from_metric,
        to_metric,
        judge_version,
        since_seq,
    )
}

fn collect_relation_points_internal(
    ledger: &Ledger,
    goal_filter: Option<&str>,
    from_metric: &str,
    to_metric: &str,
    fallback_judge_version: u64,
    since_seq: Option<u64>,
) -> Result<Vec<RelationPoint>> {
    struct StoredPred {
        seq: u64,
        local_x: f64,
        predicted_y: Option<f64>,
        predicted_hw: Option<f64>,
        predicted_at_s: i64,
        judge_version: u64,
    }

    // Map outside_id -> action_id and action_id -> goal from action table.
    let mut outside_to_action: BTreeMap<String, String> = BTreeMap::new();
    let mut action_to_goal: BTreeMap<String, String> = BTreeMap::new();
    {
        let mut stmt = ledger
            .connection()
            .prepare("SELECT id, goal, outside_id FROM action")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let aid: String = r.get(0)?;
            let goal: String = r.get(1)?;
            let oid: Option<String> = r.get(2)?;
            action_to_goal.insert(aid.clone(), goal);
            if let Some(o) = oid {
                outside_to_action.insert(o, aid);
            }
        }
    }

    let events = ledger.all_events()?;
    let mut preds_by_action: BTreeMap<String, StoredPred> = BTreeMap::new();
    let mut points: Vec<RelationPoint> = Vec::new();
    // Track historical judge version per goal as events unfold in chronological `seq` order
    // (used when legacy `prediction.recorded` events lack an explicit `judge_version` field).
    let mut locked_judge_version_by_goal: BTreeMap<String, u64> = BTreeMap::new();
    let mut judge_id_to_meta: BTreeMap<String, (String, u64)> = BTreeMap::new();

    for ev in &events {
        if ev.event_type == "judge.changed" {
            let jid = ev.data.get("id").and_then(Value::as_str).unwrap_or("");
            let goal_opt = ev.data.get("goal").and_then(Value::as_str);
            let ver_opt = ev.data.get("version").and_then(Value::as_u64);
            let state = ev.data.get("state").and_then(Value::as_str).unwrap_or("");
            if !jid.is_empty() {
                if let (Some(g), Some(v)) = (goal_opt, ver_opt) {
                    judge_id_to_meta.insert(jid.to_string(), (g.to_string(), v));
                }
            }
            let resolved = match (goal_opt, ver_opt) {
                (Some(g), Some(v)) => Some((g.to_string(), v)),
                _ => judge_id_to_meta.get(jid).cloned(),
            };
            if let Some((g, v)) = resolved {
                if state == "locked" {
                    locked_judge_version_by_goal.insert(g, v);
                } else {
                    locked_judge_version_by_goal.entry(g).or_insert(v);
                }
            }
        }

        if let Some(min_seq) = since_seq {
            if ev.seq < min_seq {
                continue;
            }
        }
        if ev.event_type == "prediction.recorded" {
            let Some(aid) = ev.data.get("action").and_then(Value::as_str) else {
                continue;
            };
            let pred_goal = ev
                .data
                .get("goal")
                .and_then(Value::as_str)
                .map(String::from)
                .or_else(|| action_to_goal.get(aid).cloned());
            if let Some(gf) = goal_filter {
                if pred_goal.as_deref() != Some(gf) {
                    continue;
                }
            }
            let metric = ev.data.get("metric").and_then(Value::as_str).unwrap_or("");
            let local_m = ev
                .data
                .get("local_metric")
                .and_then(Value::as_str)
                .unwrap_or("");
            if metric != to_metric || (!local_m.is_empty() && local_m != from_metric) {
                continue;
            }
            let Some(local_x) = ev.data.get("local_value").and_then(Value::as_f64) else {
                continue;
            };
            let relation_fitted = ev
                .data
                .get("relation_fitted")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let predicted_y = if relation_fitted {
                ev.data.get("mean").and_then(Value::as_f64)
            } else {
                None
            };
            let predicted_hw = if relation_fitted {
                ev.data
                    .get("error")
                    .and_then(Value::as_f64)
                    .filter(|&e| e > 0.0)
            } else {
                None
            };
            let pred_ts = ev
                .data
                .get("predicted_at")
                .and_then(Value::as_str)
                .unwrap_or(ev.ts.as_str());
            let Ok(pred_dt) = DateTime::parse_from_rfc3339(pred_ts) else {
                continue;
            };
            let predicted_at_s = pred_dt.timestamp();
            let point_judge_version = ev
                .data
                .get("judge_version")
                .and_then(Value::as_u64)
                .or_else(|| {
                    pred_goal
                        .as_deref()
                        .and_then(|g| locked_judge_version_by_goal.get(g).copied())
                })
                .unwrap_or(fallback_judge_version);
            preds_by_action.insert(
                aid.to_string(),
                StoredPred {
                    seq: ev.seq,
                    local_x,
                    predicted_y,
                    predicted_hw,
                    predicted_at_s,
                    judge_version: point_judge_version,
                },
            );
        } else if ev.event_type == "observation.recorded" {
            let unexplained = ev
                .data
                .get("unexplained")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // Spec 11 §11.5 / M5-T20: unexplained jumps NEVER enter any relation!
            if unexplained {
                continue;
            }
            let metric = ev.data.get("metric").and_then(Value::as_str).unwrap_or("");
            if metric != to_metric {
                continue;
            }
            let Some(val) = ev.data.get("value").and_then(Value::as_f64) else {
                continue;
            };
            let Some(raw_action) = ev.data.get("action").and_then(Value::as_str) else {
                continue;
            };
            let action_id = outside_to_action
                .get(raw_action)
                .map(String::as_str)
                .unwrap_or(raw_action);
            let Some(pred) = preds_by_action.get(action_id) else {
                continue;
            };
            // Every prediction MUST precede its observation!
            if pred.seq >= ev.seq {
                continue;
            }
            // Skip unparseable or non-string `at_source` instead of fabricating a timestamp!
            let obs_ts_str = match ev.data.get("at_source") {
                Some(Value::String(s)) => s.as_str(),
                Some(Value::Null) | None => ev.ts.as_str(),
                Some(_) => continue,
            };
            let Ok(obs_dt) = DateTime::parse_from_rfc3339(obs_ts_str) else {
                continue;
            };
            let obs_ts_s = obs_dt.timestamp();
            if pred.predicted_at_s > obs_ts_s {
                continue;
            }
            points.push(RelationPoint {
                x: pred.local_x,
                y: val,
                timestamp_s: obs_ts_s,
                judge_version: pred.judge_version,
                predicted_y: pred.predicted_y,
                predicted_half_width: pred.predicted_hw,
            });
        }
    }

    Ok(points)
}

fn parse_relation_conditions(conditions: Option<String>) -> (Option<String>, Option<u64>) {
    let Some(raw) = conditions else {
        return (None, None);
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return (None, None);
    };
    let goal = val
        .get("goal")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let judge_version = val.get("judge_version").and_then(Value::as_u64);
    (goal, judge_version)
}

/// Loads the latest stored relation for `(lineage, evaluator_id, from_metric, to_metric)`.
pub fn latest_relation(
    ledger: &Ledger,
    lineage: &str,
    evaluator_id: &str,
    from_metric: &str,
    to_metric: &str,
) -> Result<Option<RelationRecord>> {
    struct RawRelationRow {
        id: String,
        lineage: String,
        evaluator_id: String,
        from_metric: String,
        to_metric: String,
        slope: f64,
        intercept: f64,
        residual: f64,
        points: i64,
        state_s: String,
        at: String,
        conditions: Option<String>,
    }

    let row = ledger
        .connection()
        .query_row(
            "SELECT id, lineage, evaluator_id, from_metric, to_metric, slope, intercept, \
             residual, points, state, at, conditions \
             FROM calibration \
             WHERE kind = 'relation' AND lineage = ?1 AND evaluator_id = ?2 \
               AND from_metric = ?3 AND to_metric = ?4 \
             ORDER BY rowid DESC LIMIT 1",
            rusqlite::params![lineage, evaluator_id, from_metric, to_metric],
            |r| {
                Ok(RawRelationRow {
                    id: r.get(0)?,
                    lineage: r.get(1)?,
                    evaluator_id: r.get(2)?,
                    from_metric: r.get(3)?,
                    to_metric: r.get(4)?,
                    slope: r.get(5)?,
                    intercept: r.get(6)?,
                    residual: r.get(7)?,
                    points: r.get(8)?,
                    state_s: r.get(9)?,
                    at: r.get(10)?,
                    conditions: r.get(11)?,
                })
            },
        )
        .optional()?;

    let Some(RawRelationRow {
        id,
        lineage,
        evaluator_id,
        from_metric,
        to_metric,
        slope,
        intercept,
        residual,
        points,
        state_s,
        at,
        conditions,
    }) = row
    else {
        return Ok(None);
    };

    let state = match state_s.as_str() {
        "unproven" => RelationState::Unproven,
        "proven" => RelationState::Proven,
        "stale" => RelationState::Stale,
        other => {
            return Err(ReleaseError::InvalidInput(format!(
                "invalid relation state '{other}'"
            )));
        }
    };
    let (goal, judge_version) = parse_relation_conditions(conditions);

    Ok(Some(RelationRecord {
        id,
        lineage,
        evaluator_id,
        from_metric,
        to_metric,
        slope,
        intercept,
        residual,
        points: points.max(0) as usize,
        state,
        at,
        goal,
        judge_version,
    }))
}

/// Loads the latest stored relation for a specific `goal_id`.
pub fn latest_relation_for_goal(
    ledger: &Ledger,
    goal_id: &str,
    lineage: &str,
    evaluator_id: &str,
    from_metric: &str,
    to_metric: &str,
) -> Result<Option<RelationRecord>> {
    let all = list_latest_relations_for_goal(ledger, goal_id)?;
    Ok(all.into_iter().find(|r| {
        r.lineage == lineage
            && r.evaluator_id == evaluator_id
            && r.from_metric == from_metric
            && r.to_metric == to_metric
    }))
}

/// Lists all latest relations (grouped by `(goal, lineage, evaluator_id, from_metric, to_metric)`).
pub fn list_latest_relations(ledger: &Ledger) -> Result<Vec<RelationRecord>> {
    let mut stmt = ledger.connection().prepare(
        "SELECT id, lineage, evaluator_id, from_metric, to_metric, slope, intercept, \
         residual, points, state, at, conditions \
         FROM calibration \
         WHERE kind = 'relation' \
         ORDER BY rowid ASC",
    )?;
    #[allow(clippy::type_complexity)]
    let mut by_key: BTreeMap<(Option<String>, String, String, String, String), RelationRecord> =
        BTreeMap::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        let lineage: String = r.get(1)?;
        let evaluator_id: String = r.get(2)?;
        let from_metric: String = r.get(3)?;
        let to_metric: String = r.get(4)?;
        let slope: f64 = r.get(5)?;
        let intercept: f64 = r.get(6)?;
        let residual: f64 = r.get(7)?;
        let points: i64 = r.get(8)?;
        let state_s: String = r.get(9)?;
        let at: String = r.get(10)?;
        let conditions: Option<String> = r.get(11)?;
        let state = match state_s.as_str() {
            "unproven" => RelationState::Unproven,
            "proven" => RelationState::Proven,
            "stale" => RelationState::Stale,
            other => {
                return Err(ReleaseError::InvalidInput(format!(
                    "invalid relation state '{other}'"
                )));
            }
        };
        let (goal, judge_version) = parse_relation_conditions(conditions);
        let key = (
            goal.clone(),
            lineage.clone(),
            evaluator_id.clone(),
            from_metric.clone(),
            to_metric.clone(),
        );
        by_key.insert(
            key,
            RelationRecord {
                id,
                lineage,
                evaluator_id,
                from_metric,
                to_metric,
                slope,
                intercept,
                residual,
                points: points.max(0) as usize,
                state,
                at,
                goal,
                judge_version,
            },
        );
    }
    Ok(by_key.into_values().collect())
}

/// Lists all latest relations belonging strictly to `goal_id`.
pub fn list_latest_relations_for_goal(
    ledger: &Ledger,
    goal_id: &str,
) -> Result<Vec<RelationRecord>> {
    Ok(list_latest_relations(ledger)?
        .into_iter()
        .filter(|r| r.goal.as_deref() == Some(goal_id))
        .collect())
}

/// Checks whether a `local` verdict under a `blocks` judge may confirm a base or lead to an action.
///
/// Enforces Spec 11 §8 & §10.2 (M5-T18): `unproven` and `stale` relations confirm NOTHING and
/// feed NO actions; only `RelationState::Proven` (with `audit_passed = true` for base confirmation)
/// is permitted.
pub fn check_local_verdict_permission(
    relation_state: Option<RelationState>,
    audit_passed: bool,
    action: VerdictAction,
) -> std::result::Result<(), String> {
    verdict_permission_check(
        EvidenceOrigin::Measured,
        MetricRung::Local,
        JudgeKind::Blocks,
        relation_state,
        VerdictMarks::default(),
        audit_passed,
        false,
        action,
    )
}

/// A verdict summary tagged with its metric rung for rung-precedence resolution.
#[derive(Debug, Clone, PartialEq)]
pub struct RungVerdict {
    pub id: String,
    pub rung: MetricRung,
    pub origin: EvidenceOrigin,
    pub outcome: Outcome,
    pub mean: f64,
}

fn rung_rank(rung: MetricRung) -> u8 {
    match rung {
        MetricRung::Local => 0,
        MetricRung::Leading => 1,
        MetricRung::Outcome => 2,
    }
}

/// Enforces Spec 11 §8: a verdict of a higher rung (`outcome > leading > local`) on the same
/// candidate ALWAYS replaces a lower-rung verdict; `local` evidence is never added up to outweigh
/// an `observed` or `owner` result.
pub fn resolve_candidate_verdict_by_rung(verdicts: &[RungVerdict]) -> Option<&RungVerdict> {
    verdicts.iter().max_by_key(|v| rung_rank(v.rung))
}

/// Structured report produced for `hx goal show [<goal>]` (`docs/spec/09-owner-controls.md` §10.2,
/// `docs/spec/11-goals-and-judges.md` §11.6, M5-T18, M5-T21).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalShowReport {
    pub goal_id: String,
    pub statement: String,
    pub state: String,
    pub horizon: Option<String>,
    pub done_text: String,
    pub done_metric: Option<String>,
    pub done_target: Option<f64>,
    /// The value of the record that counts toward the done rule, as `hx goal close` finds it.
    pub latest_outcome_value: Option<f64>,
    #[serde(default)]
    pub outcome_record: Option<String>,
    /// Why that record meets the rule, or why nothing does.
    #[serde(default)]
    pub outcome_why: Option<String>,
    pub distance_to_done: Option<f64>,
    pub judge_id: Option<String>,
    pub judge_state: Option<String>,
    pub relations: Vec<RelationRecord>,
    pub actions_sent_total: u64,
    pub forecast_state: RelationState,
    /// `None` whenever forecast relation is `unproven` or `stale` (D55, M5-T18).
    pub forecast_chance: Option<f64>,
    /// Always `"no chance: forecast unproven"` or `"no chance: forecast stale"` when unproven/stale.
    pub chance_display: String,
}

/// Builds the `hx goal show` report strictly from the ledger.
///
/// Guarantees (Spec 11 §11.6, D55, M5-T18):
/// - NEVER prints a probability or chance while the forecast relation is `unproven` or `stale`.
/// - Prints `"no chance: forecast unproven"` (or `"no chance: forecast stale"`) with the reason.
pub fn build_goal_show_report(
    ledger: &Ledger,
    goal_id: &str,
    forecast_metric_from: Option<&str>,
    proven_forecast_chance: Option<f64>,
) -> Result<GoalShowReport> {
    let (state, charter, _raw, done_rule) = load_charter(ledger, goal_id)?;

    let judge_row: Option<(String, String)> = ledger
        .connection()
        .query_row(
            "SELECT id, state FROM judge WHERE goal = ?1 ORDER BY version DESC LIMIT 1",
            [goal_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (judge_id, judge_state) = match judge_row {
        Some((jid, jst)) => (Some(jid), Some(jst)),
        None => (None, None),
    };

    let done_metric = done_rule.as_ref().map(|r| r.metric.clone());
    let done_target = done_rule.as_ref().map(|r| r.value);

    let standing = done_standing(ledger, goal_id)?;
    let evidence = standing.as_ref().and_then(|s| s.evidence.as_ref());
    let latest_outcome_value = evidence.map(|e| e.value);
    let outcome_record = evidence.and_then(|e| e.record_id.clone());
    let distance_to_done = standing.as_ref().and_then(|s| s.missing);

    let relations = list_latest_relations_for_goal(ledger, goal_id)?;

    // Look up the forecast relation (from readings/leading metric to outcome metric at horizon).
    let forecast_rel = relations.iter().find(|r| {
        let to_matches = done_metric.as_deref().is_some_and(|dm| r.to_metric == dm);
        let from_matches = forecast_metric_from.is_none_or(|fm| r.from_metric == fm);
        to_matches && from_matches
    });

    let (forecast_state, forecast_chance, chance_display) = match forecast_rel {
        Some(rel) if rel.state == RelationState::Proven => {
            if let Some(p) =
                proven_forecast_chance.filter(|p| p.is_finite() && (0.0..=1.0).contains(p))
            {
                (
                    RelationState::Proven,
                    Some(p),
                    format!(
                        "chance: {:.1}% (forecast proven, {} points)",
                        p * 100.0,
                        rel.points
                    ),
                )
            } else {
                (
                    RelationState::Unproven,
                    None,
                    "no chance: forecast unproven (no scored horizon forecast)".to_string(),
                )
            }
        }
        Some(rel) if rel.state == RelationState::Stale => (
            RelationState::Stale,
            None,
            format!(
                "no chance: forecast stale (relation {} -> {} is stale)",
                rel.from_metric, rel.to_metric
            ),
        ),
        _ => (
            RelationState::Unproven,
            None,
            "no chance: forecast unproven".to_string(),
        ),
    };

    let actions_sent_total: i64 = ledger.connection().query_row(
        "SELECT COUNT(*) FROM action WHERE goal = ?1 AND state IN ('sent','handed','done','unknown') AND canary = 0",
        [goal_id],
        |r| r.get(0),
    )?;

    Ok(GoalShowReport {
        goal_id: goal_id.to_string(),
        statement: charter.goal.statement,
        state: state.as_str().to_string(),
        horizon: charter.goal.horizon,
        done_text: charter.done.text,
        done_metric,
        done_target,
        latest_outcome_value,
        outcome_record,
        outcome_why: standing.map(|s| s.why),
        distance_to_done,
        judge_id,
        judge_state,
        relations,
        actions_sent_total: actions_sent_total.max(0) as u64,
        forecast_state,
        forecast_chance,
        chance_display,
    })
}

/// Formats a [`GoalShowReport`] as plain text for `hx goal show`.
pub fn format_goal_show(report: &GoalShowReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("goal: {} ({})\n", report.goal_id, report.state));
    out.push_str(&format!("statement: {}\n", report.statement));
    if let Some(ref h) = report.horizon {
        out.push_str(&format!("horizon: {h}\n"));
    }
    out.push_str(&format!("done: {}\n", report.done_text));
    if let (Some(ref m), Some(t)) = (&report.done_metric, report.done_target) {
        out.push_str(
            &match (report.latest_outcome_value, report.distance_to_done) {
                (Some(v), Some(d)) => format!(
                    "progress: {m} = {v:.1} / target {t:.1} (distance {d:.1}, {})\n",
                    report.outcome_record.as_deref().unwrap_or("no record")
                ),
                _ => format!(
                    "progress: {m} = none / target {t:.1} ({})\n",
                    report.outcome_why.as_deref().unwrap_or("unknown")
                ),
            },
        );
    }
    out.push_str(&format!("forecast: {}\n", report.chance_display));
    if let Some(ref jid) = report.judge_id {
        out.push_str(&format!(
            "judge: {jid} ({})\n",
            report.judge_state.as_deref().unwrap_or("unknown")
        ));
    }
    out.push_str(&format!("actions_sent: {}\n", report.actions_sent_total));
    for rel in &report.relations {
        out.push_str(&format!(
            "relation: {} -> {} state={} points={} slope={:.3} intercept={:.3}\n",
            rel.from_metric,
            rel.to_metric,
            rel.state.as_str(),
            rel.points,
            rel.slope,
            rel.intercept
        ));
    }
    out
}

/// Finalizes a goal at its horizon (Spec 11 §11.6, D55):
/// - If `done_rule` is satisfied by `outcome` evidence of the required origin (`observed`/`measured`/`owner`),
///   closes as `done`.
/// - Otherwise emits `alert.sent` (`horizon_reached`) and closes normally as `ended` without promising an outcome!
pub fn close_goal_at_horizon(
    ledger: &mut Ledger,
    goal_id: &str,
    outcome_evidence: Option<&DoneEvidence>,
) -> Result<CharterState> {
    let (_state, _charter, _raw, done_rule) = load_charter(ledger, goal_id)?;
    let reached_done = match (&done_rule, outcome_evidence) {
        (Some(rule), Some(ev)) => {
            ev.metric == rule.metric
                && ev.origin == rule.origin
                && ev.origin != "graded"
                && ev.rung == "outcome"
                && rule.satisfied_by_value(ev.value)
        }
        _ => false,
    };

    if reached_done {
        close_charter(
            ledger,
            goal_id,
            CharterState::Done,
            outcome_evidence,
            Some("done_rule satisfied at horizon"),
            "owner",
        )?;
        Ok(CharterState::Done)
    } else {
        ledger.append(
            "alert.sent",
            "release",
            json!({
                "code": "horizon_reached",
                "goal": goal_id,
                "detail": "goal reached horizon short of done_rule; ending normally as 'ended'",
            }),
        )?;
        close_charter(
            ledger,
            goal_id,
            CharterState::Ended,
            None,
            Some("horizon reached without meeting done_rule (D55)"),
            "owner",
        )?;
        Ok(CharterState::Ended)
    }
}
