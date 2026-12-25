//! The D39 release rule: `P_now`, `h`, `P_later`, like-with-like official run
//! comparison, exclusive runs from watcher copy history, rider zero-credit
//! enforcement, and full record-ID provenance
//! (`docs/spec/08-privacy-and-release.md` §6–§7 & §11, `docs/EVIDENCE.md` §3, M3-03).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use hx_judge::{
    compute_chance, evaluate_chance_for_tree, exact_mean, exact_sum, CalibrationRecord,
    ChanceOutput, LiveBar, TreeChanceRequest,
};

use crate::error::{ReleaseError, Result};

/// Immediate release threshold (D39): recommend unconditionally when `P_now >= 0.80`.
pub const THRESHOLD_RELEASE_NOW: f64 = 0.80;

/// Absolute floor (D39): NEVER recommend below `0.50`, whatever `h` is.
pub const THRESHOLD_NEVER_BELOW: f64 = 0.50;

/// Recommendation produced by the D39 release rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Recommendation {
    Release,
    Wait,
    Never,
}

impl Recommendation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Wait => "wait",
            Self::Never => "never",
        }
    }
}

/// One scored or filed official run observation from the watcher / public list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OfficialRunObservation {
    pub item_id: String,
    pub tree: String,
    pub filed_at: DateTime<Utc>,
    pub scored_at: Option<DateTime<Utc>>,
    pub score: Option<f64>,
    pub ours: bool,
    pub conditions: BTreeMap<String, Value>,
}

/// One piece contribution inside our tree (riders earn 0 credit per D22).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PieceContribution {
    pub piece_id: String,
    pub verdict_id: Option<String>,
    pub is_rider: bool,
    pub measured_gain: f64,
}

/// Historical base-change decay observation for discounting queued pieces in `P_later`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaseChangeDecay {
    pub piece_id: String,
    pub record_id: String,
    pub value_before: f64,
    pub value_after: f64,
}

/// Queued private work counted toward `P_later` (Spec 08 §7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum QueuedWorkItem {
    /// Private piece awaiting stack confirmation.
    PrivatePiece {
        piece_id: String,
        verdict_id: String,
        last_measured_gain: f64,
        is_rider: bool,
        estimated_jobs: f64,
    },
    /// Priced question with builders at work (`ceiling * capture_ratio`).
    PricedQuestion {
        question_id: String,
        price_claim_id: String,
        ceiling_value: f64,
        capture_ratio: f64,
        estimated_jobs: f64,
    },
}

/// Record of past release exclusive-run counts from watcher copy history (Spec 08 §11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastReleaseExclusivity {
    pub release_id: String,
    /// Number of our official runs scored before any rival copy was scored.
    pub exclusive_runs_scored: usize,
}

/// Ledger record IDs backing every input to a [`ReleaseRuleDecision`] (M3-03).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleProvenance {
    pub tree_id: String,
    pub parent_item_id: String,
    pub diff_verdict_id: String,
    pub calibration_id: String,
    pub bar_record_id: String,
    pub piece_ids: Vec<String>,
    pub rider_ids_zero_credit: Vec<String>,
    pub queued_work_record_ids: Vec<String>,
    pub decay_record_ids: Vec<String>,
    pub field_item_ids: Vec<String>,
    pub exclusivity_release_ids: Vec<String>,
}

/// Complete input to [`evaluate_release_rule`].
#[derive(Debug, Clone)]
pub struct ReleaseRuleInput {
    pub tree_id: String,
    pub lineage: String,
    pub marked_ceiling: bool,
    pub has_official_evaluator: bool,
    pub live_bar: Option<LiveBar>,
    pub bar_record_id: String,
    pub calibration: Option<CalibrationRecord>,
    pub calibration_id: String,
    /// Public parent official mean (already filtered to like conditions) and its record ID.
    pub parent_item_id: String,
    pub parent_official_mean: f64,
    /// Measured difference of our non-rider tree against the public parent (from verdict).
    pub measured_diff: f64,
    pub diff_verdict_id: String,
    /// Standard error of `measured_diff` (`job_error / sqrt(jobs)`).
    pub s_local: f64,
    /// Pieces carried in this tree; riders are explicitly credited `0.0` (D22).
    pub pieces: Vec<PieceContribution>,
    /// Official run spread `s_official` (in like conditions).
    pub s_official: f64,
    /// Official bad-draw share `b` (e.g. `0.1`).
    pub bad_draw_rate: f64,
    /// Past release exclusive-run history from watcher (`k = min(2, median)`, `1` if empty).
    pub past_exclusivity: Vec<PastReleaseExclusivity>,
    /// Optional explicit override for `k` (1 or 2) when testing worked examples directly.
    pub exclusive_runs_override: Option<usize>,
    /// Queued private work for `P_later`.
    pub queued_work: Vec<QueuedWorkItem>,
    /// Historical base-change value retention observations (`keep = median(after / before)`).
    pub base_change_decays: Vec<BaseChangeDecay>,
    /// Measuring service rate in jobs/hour for computing `hours` of queued work.
    pub service_jobs_per_hour: f64,
    /// Optional explicit override for `hours` (for worked examples / replay).
    pub hours_override: Option<f64>,
    /// Public list observations used to compute `h` (hourly field pass hazard).
    pub public_runs: Vec<OfficialRunObservation>,
    /// Target run conditions for like-with-like filtering (empty matches all).
    pub target_conditions: BTreeMap<String, Value>,
    /// Evaluation timestamp for the `h` lookback window (default last 2 hours).
    pub now: DateTime<Utc>,
    /// Lookback window in hours for `h` (Spec 08 §7: 2.0 hours).
    pub hazard_window_hours: f64,
    /// Optional explicit override for `h` (for worked examples).
    pub hazard_override: Option<f64>,
}

/// Complete output of the D39 release rule with every input and its record ID.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseRuleDecision {
    pub recommendation: Recommendation,
    pub reason: String,
    pub p_now: f64,
    pub p_one_run: f64,
    pub p_later: f64,
    pub h: f64,
    pub hours: f64,
    /// `P_later * (1 - h)^hours`.
    pub wait_value: f64,
    pub exclusive_runs: usize,
    pub keep_ratio: f64,
    pub queued_discounted_gain: f64,
    pub m_now: f64,
    pub m_later: f64,
    pub chance_now: ChanceOutput,
    pub chance_later: ChanceOutput,
    pub field_runs_per_hour: f64,
    pub field_mean_pass_chance: f64,
    pub provenance: RuleProvenance,
}

/// Filters official run observations to those matching all key-value pairs in
/// `target_conditions` ("like with like", Spec 08 §6 & §11).
pub fn filter_like_conditions<'a>(
    runs: &'a [OfficialRunObservation],
    target_conditions: &BTreeMap<String, Value>,
) -> Vec<&'a OfficialRunObservation> {
    if target_conditions.is_empty() {
        return runs.iter().collect();
    }
    runs.iter()
        .filter(|r| {
            target_conditions
                .iter()
                .all(|(k, v)| r.conditions.get(k) == Some(v))
        })
        .collect()
}

/// Computes official spread `s_official` and bad-draw share `b` across same-tree runs
/// in like conditions (Spec 08 §6 & §11).
///
/// A run is classified as a bad draw if it falls more than `bad_draw_drop_threshold`
/// (e.g. `3.0` units) below the median of its tree's scored runs in like conditions.
pub fn estimate_official_spread_and_bad_draw(
    runs: &[OfficialRunObservation],
    target_conditions: &BTreeMap<String, Value>,
    bad_draw_drop_threshold: f64,
) -> Option<(f64, f64, usize)> {
    let matched = filter_like_conditions(runs, target_conditions);
    let mut by_tree: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for r in matched {
        if let Some(s) = r.score {
            if s.is_finite() {
                by_tree.entry(r.tree.as_str()).or_default().push(s);
            }
        }
    }

    let mut total_scored = 0usize;
    let mut bad_count = 0usize;
    let mut within_tree_residuals: Vec<f64> = Vec::new();
    let mut tree_groups = 0usize;

    for scores in by_tree.values() {
        if scores.len() < 2 {
            continue;
        }
        let med = median_f64(scores)?;
        let mut good_scores = Vec::new();
        for &s in scores {
            total_scored += 1;
            if med - s >= bad_draw_drop_threshold {
                bad_count += 1;
            } else {
                good_scores.push(s);
            }
        }
        if good_scores.len() >= 2 {
            tree_groups += 1;
            let tree_mean = exact_mean(&good_scores)?;
            for s in good_scores {
                within_tree_residuals.push(s - tree_mean);
            }
        }
    }

    let n = within_tree_residuals.len();
    if total_scored == 0 || tree_groups == 0 || n <= tree_groups {
        return None;
    }

    let sq_residuals: Vec<f64> = within_tree_residuals.iter().map(|&r| r * r).collect();
    let ss = exact_sum(&sq_residuals);
    let s_official = (ss / ((n - tree_groups) as f64)).max(0.0).sqrt();
    let b = (bad_count as f64) / (total_scored as f64);
    Some((s_official, b, total_scored))
}

/// Computes `k` (exclusive runs) from watcher copy history (`docs/spec/08-privacy-and-release.md` §11):
/// `min(2, median over past releases)`, or `1` while there is no history.
pub fn compute_exclusive_runs_k(history: &[PastReleaseExclusivity]) -> usize {
    if history.is_empty() {
        return 1;
    }
    let mut counts: Vec<usize> = history.iter().map(|h| h.exclusive_runs_scored).collect();
    counts.sort_unstable();
    let mid = counts.len() / 2;
    let med = if counts.len() % 2 == 1 {
        counts[mid]
    } else {
        // Conservative lower-or-rounded median capped at [1, 2].
        (counts[mid - 1] + counts[mid]) / 2
    };
    med.clamp(1, 2)
}

/// Computes the ledger's median retention ratio `keep` across past base changes
/// (`docs/spec/08-privacy-and-release.md` §7): `median(value_after / value_before)`
/// clamped to `[0.0, 1.0]`. Defaults to `1.0` when no base-change history exists.
pub fn compute_base_change_keep_ratio(decays: &[BaseChangeDecay]) -> f64 {
    let mut ratios: Vec<f64> = decays
        .iter()
        .filter(|d| d.value_before > 0.0 && d.value_after.is_finite() && d.value_before.is_finite())
        .map(|d| (d.value_after / d.value_before).clamp(0.0, 1.0))
        .collect();
    if ratios.is_empty() {
        return 1.0;
    }
    ratios.sort_by(|a, b| a.total_cmp(b));
    median_f64(&ratios).unwrap_or(1.0).clamp(0.0, 1.0)
}

/// Estimates the hourly field pass hazard `h` from public list runs in like conditions
/// (`docs/spec/08-privacy-and-release.md` §7):
/// `h = 1 - (1 - p)^n`, where `n` is rival runs filed per hour over the lookback window
/// and `p` is the mean chance that one rival run passes `bar + step`.
pub fn estimate_field_hazard(
    public_runs: &[OfficialRunObservation],
    target_conditions: &BTreeMap<String, Value>,
    live_bar: LiveBar,
    s_official: f64,
    bad_draw_rate: f64,
    now: DateTime<Utc>,
    window_hours: f64,
) -> (f64, f64, f64, Vec<String>) {
    let window_h = if window_hours.is_finite() && window_hours > 0.0 {
        window_hours
    } else {
        2.0
    };
    let window_start = now - chrono::Duration::milliseconds((window_h * 3_600_000.0) as i64);

    let like_runs = filter_like_conditions(public_runs, target_conditions);

    // Group scored rival runs by tree (all history in like conditions) to estimate each rival tree's mean.
    let mut rival_scores_by_tree: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for r in &like_runs {
        if !r.ours {
            if let Some(s) = r.score {
                if s.is_finite() {
                    rival_scores_by_tree
                        .entry(r.tree.as_str())
                        .or_default()
                        .push(s);
                }
            }
        }
    }

    let mut recent_field_runs: Vec<&OfficialRunObservation> = Vec::new();
    let mut used_ids: Vec<String> = Vec::new();
    for r in &like_runs {
        if !r.ours && r.filed_at >= window_start && r.filed_at <= now {
            recent_field_runs.push(r);
            used_ids.push(r.item_id.clone());
        }
    }

    if recent_field_runs.is_empty() {
        return (0.0, 0.0, 0.0, used_ids);
    }

    let n_per_hour = (recent_field_runs.len() as f64) / window_h;

    let mut run_pass_chances: Vec<f64> = Vec::new();
    for r in &recent_field_runs {
        let tree_mean = rival_scores_by_tree
            .get(r.tree.as_str())
            .and_then(|v| exact_mean(v))
            .or(r.score);
        if let Some(m_rival) = tree_mean {
            let p_run = compute_chance(
                m_rival,
                live_bar.bar,
                live_bar.step,
                s_official,
                0.0,
                0.0,
                bad_draw_rate,
                1,
            )
            .chance;
            run_pass_chances.push(p_run);
        }
    }

    let p_mean = exact_mean(&run_pass_chances).unwrap_or(0.0).clamp(0.0, 1.0);
    let h = (1.0 - (1.0 - p_mean).powf(n_per_hour)).clamp(0.0, 1.0);
    (h, n_per_hour, p_mean, used_ids)
}

/// Evaluates the D39 release rule (`P_now`, `h`, `P_later`), enforcing:
/// - uncalibrated / ceiling / missing-live-bar refusal via `hx_judge::evaluate_chance_for_tree`,
/// - `rider` earns 0 credit (D22),
/// - `P_now >= 0.80` -> `Release`,
/// - `0.50 <= P_now < 0.80` and `P_now > P_later * (1 - h)^hours` -> `Release`, else `Wait`,
/// - `P_now < 0.50` -> `Never` (regardless of `h`),
/// - full provenance record IDs on every input.
pub fn evaluate_release_rule(input: &ReleaseRuleInput) -> Result<ReleaseRuleDecision> {
    let exclusive_runs = input
        .exclusive_runs_override
        .map(|k| k.clamp(1, 2))
        .unwrap_or_else(|| compute_exclusive_runs_k(&input.past_exclusivity));

    // Separate non-rider and rider pieces: riders explicitly earn 0 credit (D22).
    let mut piece_ids = Vec::new();
    let mut rider_ids_zero_credit = Vec::new();
    for p in &input.pieces {
        if p.is_rider {
            rider_ids_zero_credit.push(p.piece_id.clone());
        } else {
            piece_ids.push(p.piece_id.clone());
        }
    }

    // `m_now` is parent's official mean + measured difference (excluding riders).
    // When pieces are listed and ALL of them are riders, D22 grants 0 credit so
    // `measured_diff` is zeroed.
    let effective_measured_diff = if !input.pieces.is_empty() && piece_ids.is_empty() {
        0.0
    } else {
        input.measured_diff
    };
    let m_now = input.parent_official_mean + effective_measured_diff;

    let tree_req = TreeChanceRequest {
        tree_id: input.tree_id.clone(),
        lineage: input.lineage.clone(),
        marked_ceiling: input.marked_ceiling,
        has_official_evaluator: input.has_official_evaluator,
        live_bar: input.live_bar,
        calibration: input.calibration.clone(),
        predicted_mean: m_now,
        s_official: input.s_official,
        s_local: input.s_local,
        bad_draw_rate: input.bad_draw_rate,
        exclusive_runs,
    };
    let report_now = evaluate_chance_for_tree(&tree_req)?;
    let chance_now = report_now.chance;
    let live_bar = input
        .live_bar
        .expect("validated by evaluate_chance_for_tree");
    let s_offset = input
        .calibration
        .as_ref()
        .expect("validated by evaluate_chance_for_tree")
        .error;

    // Estimate or apply hourly field pass hazard `h`.
    let (h, field_runs_per_hour, field_mean_pass_chance, field_item_ids) =
        if let Some(h_ovr) = input.hazard_override {
            if !h_ovr.is_finite() || !(0.0..=1.0).contains(&h_ovr) {
                return Err(ReleaseError::InvalidInput(
                    "hazard_override must be finite in [0, 1]".to_string(),
                ));
            }
            (h_ovr, 0.0, 0.0, Vec::new())
        } else {
            estimate_field_hazard(
                &input.public_runs,
                &input.target_conditions,
                live_bar,
                input.s_official,
                input.bad_draw_rate,
                input.now,
                input.hazard_window_hours,
            )
        };

    // Compute base-change decay `keep` and `P_later`.
    let keep_ratio = compute_base_change_keep_ratio(&input.base_change_decays);
    let mut queued_discounted_gain = 0.0;
    let mut total_queued_jobs = 0.0;
    let mut queued_work_record_ids = Vec::new();

    for item in &input.queued_work {
        match item {
            QueuedWorkItem::PrivatePiece {
                piece_id,
                verdict_id,
                last_measured_gain,
                is_rider,
                estimated_jobs,
            } => {
                queued_work_record_ids.push(piece_id.clone());
                queued_work_record_ids.push(verdict_id.clone());
                if !is_rider && last_measured_gain.is_finite() && *last_measured_gain > 0.0 {
                    queued_discounted_gain += last_measured_gain * keep_ratio;
                }
                if estimated_jobs.is_finite() && *estimated_jobs > 0.0 {
                    total_queued_jobs += estimated_jobs;
                }
            }
            QueuedWorkItem::PricedQuestion {
                question_id,
                price_claim_id,
                ceiling_value,
                capture_ratio,
                estimated_jobs,
            } => {
                queued_work_record_ids.push(question_id.clone());
                queued_work_record_ids.push(price_claim_id.clone());
                if ceiling_value.is_finite()
                    && capture_ratio.is_finite()
                    && *ceiling_value > 0.0
                    && *capture_ratio > 0.0
                {
                    queued_discounted_gain += ceiling_value * capture_ratio * keep_ratio;
                }
                if estimated_jobs.is_finite() && *estimated_jobs > 0.0 {
                    total_queued_jobs += estimated_jobs;
                }
            }
        }
    }

    let hours = match input.hours_override {
        Some(h_val) if h_val.is_finite() && h_val >= 0.0 => h_val,
        Some(_) => {
            return Err(ReleaseError::InvalidInput(
                "hours_override must be finite and >= 0".to_string(),
            ));
        }
        None => {
            if total_queued_jobs > 0.0 && input.service_jobs_per_hour > 0.0 {
                total_queued_jobs / input.service_jobs_per_hour
            } else {
                0.0
            }
        }
    };

    let m_later = m_now + queued_discounted_gain;
    let chance_later = compute_chance(
        m_later,
        live_bar.bar,
        live_bar.step,
        input.s_official,
        s_offset,
        input.s_local,
        input.bad_draw_rate,
        exclusive_runs,
    );

    let p_now = chance_now.chance;
    let p_later = chance_later.chance;
    let wait_value = p_later * (1.0 - h).powf(hours);

    let (recommendation, reason) = decide_d39(p_now, p_later, h, hours);

    let provenance = RuleProvenance {
        tree_id: input.tree_id.clone(),
        parent_item_id: input.parent_item_id.clone(),
        diff_verdict_id: input.diff_verdict_id.clone(),
        calibration_id: input.calibration_id.clone(),
        bar_record_id: input.bar_record_id.clone(),
        piece_ids,
        rider_ids_zero_credit,
        queued_work_record_ids,
        decay_record_ids: input
            .base_change_decays
            .iter()
            .map(|d| d.record_id.clone())
            .collect(),
        field_item_ids,
        exclusivity_release_ids: input
            .past_exclusivity
            .iter()
            .map(|e| e.release_id.clone())
            .collect(),
    };

    Ok(ReleaseRuleDecision {
        recommendation,
        reason,
        p_now,
        p_one_run: chance_now.chance_one_run,
        p_later,
        h,
        hours,
        wait_value,
        exclusive_runs,
        keep_ratio,
        queued_discounted_gain,
        m_now,
        m_later,
        chance_now,
        chance_later,
        field_runs_per_hour,
        field_mean_pass_chance,
        provenance,
    })
}

/// Pure D39 decision rule (`docs/spec/08-privacy-and-release.md` §7):
/// - `P_now < 0.50` -> `Never`
/// - `P_now >= 0.80` -> `Release`
/// - `0.50 <= P_now < 0.80` and `P_now > P_later * (1 - h)^hours` -> `Release`
/// - otherwise -> `Wait`
pub fn decide_d39(p_now: f64, p_later: f64, h: f64, hours: f64) -> (Recommendation, String) {
    let wait_value = p_later * (1.0 - h).powf(hours);
    if p_now < THRESHOLD_NEVER_BELOW {
        (
            Recommendation::Never,
            format!(
                "P_now ({:.1}%) is below the 50% floor (D39): never recommend",
                p_now * 100.0
            ),
        )
    } else if p_now >= THRESHOLD_RELEASE_NOW {
        (
            Recommendation::Release,
            format!(
                "P_now ({:.1}%) is at least 80% (D39): recommend release",
                p_now * 100.0
            ),
        )
    } else if p_now > wait_value {
        (
            Recommendation::Release,
            format!(
                "P_now ({:.1}%) >= 50% and exceeds P_later*(1-h)^hours ({:.1}%): recommend release",
                p_now * 100.0,
                wait_value * 100.0
            ),
        )
    } else {
        (
            Recommendation::Wait,
            format!(
                "P_now ({:.1}%) does not exceed P_later*(1-h)^hours ({:.1}%): wait",
                p_now * 100.0,
                wait_value * 100.0
            ),
        )
    }
}

fn median_f64(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    if n % 2 == 1 {
        Some(sorted[n / 2])
    } else {
        Some(0.5 * (sorted[n / 2 - 1] + sorted[n / 2]))
    }
}
