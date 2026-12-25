//! Calibration panel leave-one-out cross-validation (M3-02, M3-T01) and the
//! running `prediction.recorded` table of local prediction vs official result
//! (`docs/spec/04-measuring-service.md` §13, `docs/spec/02-data-model.md` §5.8).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use hx_core::Ledger;
use hx_judge::{compute_calibration, exact_mean, prediction_interval_90, PanelTreeInput};

use crate::error::{ReleaseError, Result};

/// Minimum number of fixed public panel trees required by M3-T01.
pub const MIN_PANEL_TREES: usize = 5;

/// Minimum number of held-out official means that must fall inside their 90%
/// prediction intervals for M3-T01 to pass.
pub const MIN_COVERED_OF_FIVE: usize = 4;

/// Panel tree entry tagged with its code lineage (supports both single-lineage
/// and multi-lineage panels).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineagePanelTree {
    pub lineage: String,
    pub tree: PanelTreeInput,
}

/// Fixed 5-tree panel record persisted in the ledger BEFORE running M3-T01
/// so that no favourable subset of five can be cherry-picked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixedPanelRecord {
    pub panel_id: String,
    pub evaluator_id: String,
    pub tree_ids: Vec<String>,
}

/// Result of one leave-one-out fold in M3-T01.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeaveOneOutFold {
    pub held_out_tree_id: String,
    pub lineage: String,
    pub training_tree_ids: Vec<String>,
    pub calibrated_offset: f64,
    pub calibrated_error: f64,
    pub predicted_mean: f64,
    pub official_mean: f64,
    pub official_runs: usize,
    pub s_local: f64,
    pub interval_lo: f64,
    pub interval_hi: f64,
    /// Full 90% prediction interval width in pack units (`interval_hi - interval_lo`).
    pub interval_width_units: f64,
    /// `official_mean - predicted_mean`.
    pub residual: f64,
    pub covered: bool,
}

/// Complete leave-one-out cross-validation report for M3-T01.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeaveOneOutReport {
    pub panel_id: Option<String>,
    pub evaluator_id: String,
    pub folds: Vec<LeaveOneOutFold>,
    pub covered_count: usize,
    pub total_folds: usize,
    pub passed: bool,
    pub mean_interval_width_units: f64,
    pub max_interval_width_units: f64,
}

impl LeaveOneOutReport {
    /// Formats a human-readable table printing each fold's prediction, official mean,
    /// 90% interval, interval width in units, and pass/fail status (M3-T01).
    pub fn format_summary(&self) -> String {
        let mut out = format!(
            "Leave-one-out calibration panel (evaluator={}, covered={}/{}, status={}):\n",
            self.evaluator_id,
            self.covered_count,
            self.total_folds,
            if self.passed { "PASS" } else { "FAIL" }
        );
        for f in &self.folds {
            out.push_str(&format!(
                "  tree={} lineage={} pred={:.3} official={:.3} 90%_CI=[{:.3}, {:.3}] width={:.3} units covered={}\n",
                f.held_out_tree_id,
                f.lineage,
                f.predicted_mean,
                f.official_mean,
                f.interval_lo,
                f.interval_hi,
                f.interval_width_units,
                f.covered
            ));
        }
        out.push_str(&format!(
            "  mean_width={:.3} units, max_width={:.3} units\n",
            self.mean_interval_width_units, self.max_interval_width_units
        ));
        out
    }
}

/// Fixes the panel trees in the ledger BEFORE running leave-one-out validation
/// so a favourable five cannot be picked after seeing results (M3-T01 PROPOSED).
pub fn fix_panel_trees(
    ledger: &mut Ledger,
    panel_id: &str,
    evaluator_id: &str,
    tree_ids: &[String],
) -> Result<FixedPanelRecord> {
    if panel_id.trim().is_empty() {
        return Err(ReleaseError::Panel(
            "panel_id must not be empty".to_string(),
        ));
    }
    if evaluator_id.trim().is_empty() {
        return Err(ReleaseError::Panel(
            "evaluator_id must not be empty".to_string(),
        ));
    }
    if tree_ids.len() < MIN_PANEL_TREES {
        return Err(ReleaseError::Panel(format!(
            "need at least {MIN_PANEL_TREES} fixed panel trees, got {}",
            tree_ids.len()
        )));
    }
    let unique: BTreeSet<&str> = tree_ids.iter().map(String::as_str).collect();
    if unique.len() != tree_ids.len() {
        return Err(ReleaseError::Panel(
            "fixed panel tree_ids must be distinct".to_string(),
        ));
    }

    let key = format!("panel_trees:{panel_id}");
    if ledger.get_state(&key)?.is_some() {
        return Err(ReleaseError::Panel(format!(
            "panel '{panel_id}' is already fixed in the ledger and cannot be cherry-picked"
        )));
    }

    let record = FixedPanelRecord {
        panel_id: panel_id.to_string(),
        evaluator_id: evaluator_id.to_string(),
        tree_ids: tree_ids.to_vec(),
    };

    ledger.append(
        "control.changed",
        "bench",
        json!({
            "control": key,
            "panel_id": record.panel_id,
            "evaluator_id": record.evaluator_id,
            "tree_ids": record.tree_ids,
        }),
    )?;

    Ok(record)
}

/// Loads a previously fixed panel record from the ledger.
pub fn load_fixed_panel_trees(ledger: &Ledger, panel_id: &str) -> Result<Option<FixedPanelRecord>> {
    let key = format!("panel_trees:{panel_id}");
    let Some(val) = ledger.get_state(&key)? else {
        return Ok(None);
    };
    let evaluator_id = val
        .get("evaluator_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ReleaseError::Panel("missing evaluator_id in fixed panel record".into()))?
        .to_string();
    let tree_ids: Vec<String> = val
        .get("tree_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| ReleaseError::Panel("missing tree_ids in fixed panel record".into()))?
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    Ok(Some(FixedPanelRecord {
        panel_id: panel_id.to_string(),
        evaluator_id,
        tree_ids,
    }))
}

/// Runs M3-T01 leave-one-out calibration cross-validation over 5 fixed public trees
/// from a single lineage (calibrating on the other 4 trees for each held-out tree).
pub fn run_leave_one_out(
    ledger: &Ledger,
    panel_id: &str,
    lineage: &str,
    evaluator_id: &str,
    trees: &[PanelTreeInput],
    s_official: f64,
    job_error: f64,
) -> Result<LeaveOneOutReport> {
    let wrapped: Vec<LineagePanelTree> = trees
        .iter()
        .cloned()
        .map(|tree| LineagePanelTree {
            lineage: lineage.to_string(),
            tree,
        })
        .collect();
    run_leave_one_out_multi_lineage(
        Some((ledger, panel_id)),
        evaluator_id,
        &wrapped,
        s_official,
        job_error,
    )
}

/// Runs M3-T01 leave-one-out cross-validation over 5 fixed public trees (which may belong
/// to one or more lineages; each held-out tree's lineage must have at least 2 remaining
/// training trees).
pub fn run_leave_one_out_multi_lineage(
    fixed_panel: Option<(&Ledger, &str)>,
    evaluator_id: &str,
    trees: &[LineagePanelTree],
    s_official: f64,
    job_error: f64,
) -> Result<LeaveOneOutReport> {
    if !s_official.is_finite() || s_official < 0.0 || !job_error.is_finite() || job_error < 0.0 {
        return Err(ReleaseError::InvalidInput(
            "s_official and job_error must be finite and >= 0".to_string(),
        ));
    }

    let by_id: BTreeMap<&str, &LineagePanelTree> =
        trees.iter().map(|t| (t.tree.tree_id.as_str(), t)).collect();

    let (panel_id_opt, selected_ids): (Option<String>, Vec<String>) =
        if let Some((ledger, panel_id)) = fixed_panel {
            let fixed = load_fixed_panel_trees(ledger, panel_id)?.ok_or_else(|| {
                ReleaseError::Panel(format!(
                    "panel '{panel_id}' must be fixed in the ledger before running M3-T01"
                ))
            })?;
            if fixed.evaluator_id != evaluator_id {
                return Err(ReleaseError::Panel(format!(
                    "fixed panel '{}' is bound to evaluator '{}', not '{}'",
                    panel_id, fixed.evaluator_id, evaluator_id
                )));
            }
            (Some(panel_id.to_string()), fixed.tree_ids)
        } else {
            let mut ids: Vec<String> = trees.iter().map(|t| t.tree.tree_id.clone()).collect();
            ids.sort();
            (None, ids)
        };

    if selected_ids.len() < MIN_PANEL_TREES {
        return Err(ReleaseError::Panel(format!(
            "need at least {MIN_PANEL_TREES} panel trees for M3-T01, found {}",
            selected_ids.len()
        )));
    }

    // Evaluate the first 5 fixed trees in order (calibrated on all other selected trees of
    // the same lineage — when 5 trees share one lineage, this calibrates on the exact other 4).
    let evaluation_ids = &selected_ids[..MIN_PANEL_TREES];
    let mut panel_pool: Vec<&LineagePanelTree> = Vec::with_capacity(selected_ids.len());
    for id in &selected_ids {
        let entry = by_id.get(id.as_str()).ok_or_else(|| {
            ReleaseError::Panel(format!(
                "fixed panel tree '{id}' not found in provided panel inputs"
            ))
        })?;
        panel_pool.push(*entry);
    }

    let mut folds = Vec::with_capacity(evaluation_ids.len());
    for held_id in evaluation_ids {
        let held = by_id[held_id.as_str()];
        let training: Vec<PanelTreeInput> = panel_pool
            .iter()
            .filter(|t| t.tree.tree_id != *held_id && t.lineage == held.lineage)
            .map(|t| t.tree.clone())
            .collect();

        if training.len() < 2 {
            return Err(ReleaseError::Panel(format!(
                "lineage '{}' has only {} training tree(s) when holding out '{}'; need >= 2",
                held.lineage,
                training.len(),
                held_id
            )));
        }

        let cal = compute_calibration(
            &held.lineage,
            evaluator_id,
            &training,
            s_official,
            job_error,
        )?;

        let official_mean = exact_mean(&held.tree.official_scores).ok_or_else(|| {
            ReleaseError::Panel(format!("held-out tree '{held_id}' has no official scores"))
        })?;
        let predicted_mean = held.tree.local_mean - cal.offset;
        let s_local = job_error / (held.tree.local_jobs.max(1) as f64).sqrt();
        let (interval_lo, interval_hi) = prediction_interval_90(
            predicted_mean,
            cal.error,
            s_local,
            s_official,
            held.tree.official_scores.len(),
        );
        let interval_width_units = interval_hi - interval_lo;
        let residual = official_mean - predicted_mean;
        let covered = official_mean >= interval_lo && official_mean <= interval_hi;

        let mut training_tree_ids: Vec<String> =
            training.iter().map(|t| t.tree_id.clone()).collect();
        training_tree_ids.sort();

        folds.push(LeaveOneOutFold {
            held_out_tree_id: held_id.clone(),
            lineage: held.lineage.clone(),
            training_tree_ids,
            calibrated_offset: cal.offset,
            calibrated_error: cal.error,
            predicted_mean,
            official_mean,
            official_runs: held.tree.official_scores.len(),
            s_local,
            interval_lo,
            interval_hi,
            interval_width_units,
            residual,
            covered,
        });
    }

    let covered_count = folds.iter().filter(|f| f.covered).count();
    let total_folds = folds.len();
    let widths: Vec<f64> = folds.iter().map(|f| f.interval_width_units).collect();
    let mean_interval_width_units = exact_mean(&widths).unwrap_or(0.0);
    let max_interval_width_units = widths.iter().copied().fold(0.0_f64, f64::max);
    let passed = total_folds == MIN_PANEL_TREES && covered_count >= MIN_COVERED_OF_FIVE;

    Ok(LeaveOneOutReport {
        panel_id: panel_id_opt,
        evaluator_id: evaluator_id.to_string(),
        folds,
        covered_count,
        total_folds,
        passed,
        mean_interval_width_units,
        max_interval_width_units,
    })
}

// ---------------------------------------------------------------------------
// Running `prediction.recorded` table (Spec 04 §13.2, Spec 02 §5.8)
// ---------------------------------------------------------------------------

/// One row in the running table of local prediction against official result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredictionRow {
    pub tree: String,
    pub lineage: String,
    pub evaluator_id: String,
    pub predicted_mean: f64,
    pub error: f64,
    pub calibration: Option<String>,
    pub release: Option<String>,
    pub official_mean: Option<f64>,
    pub official_runs: Option<usize>,
    pub conditions: Option<Value>,
    pub predicted_at: String,
    pub result_at: Option<String>,
    pub event_seq: u64,
}

impl PredictionRow {
    /// Returns `Some(true)` if the official mean fell within the 90% interval
    /// `predicted_mean +/- 1.645 * error`, `Some(false)` if it missed (signal to
    /// widen the calibration margin), or `None` if no official result has arrived yet.
    pub fn within_90_interval(&self) -> Option<bool> {
        let official = self.official_mean?;
        let half = 1.645 * self.error;
        Some((official - self.predicted_mean).abs() <= half)
    }
}

/// Running table built from `prediction.recorded` events in `events.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredictionTable {
    pub rows: Vec<PredictionRow>,
    pub completed_count: usize,
    pub covered_count: usize,
    pub misses_count: usize,
}

/// Appends a `prediction.recorded` event BEFORE the official result is known
/// (`docs/spec/02-data-model.md` §5.8).
#[allow(clippy::too_many_arguments)]
pub fn record_prediction(
    ledger: &mut Ledger,
    by: &str,
    tree: &str,
    lineage: &str,
    evaluator_id: &str,
    predicted_mean: f64,
    error: f64,
    calibration_id: Option<&str>,
    release_id: Option<&str>,
) -> Result<u64> {
    if !predicted_mean.is_finite() || !error.is_finite() || error <= 0.0 {
        return Err(ReleaseError::InvalidInput(
            "prediction requires finite predicted_mean and error > 0".to_string(),
        ));
    }
    let mut data = json!({
        "tree": tree,
        "lineage": lineage,
        "evaluator_id": evaluator_id,
        "mean": predicted_mean,
        "error": error,
    });
    if let Some(obj) = data.as_object_mut() {
        if let Some(cal) = calibration_id {
            obj.insert("calibration".to_string(), Value::String(cal.to_string()));
        }
        if let Some(rel) = release_id {
            obj.insert("release".to_string(), Value::String(rel.to_string()));
        }
    }
    let ev = ledger.append("prediction.recorded", by, data)?;
    Ok(ev.seq)
}

/// Appends a second `prediction.recorded` event once the official result arrives,
/// recording `official_mean`, `official_runs`, and `conditions` (`docs/spec/02-data-model.md` §5.8).
#[allow(clippy::too_many_arguments)]
pub fn record_prediction_result(
    ledger: &mut Ledger,
    by: &str,
    tree: &str,
    lineage: &str,
    evaluator_id: &str,
    predicted_mean: f64,
    error: f64,
    calibration_id: Option<&str>,
    release_id: Option<&str>,
    official_mean: f64,
    official_runs: usize,
    conditions: Value,
) -> Result<u64> {
    if !predicted_mean.is_finite()
        || !error.is_finite()
        || error <= 0.0
        || !official_mean.is_finite()
        || official_runs == 0
    {
        return Err(ReleaseError::InvalidInput(
            "prediction result requires finite values, error > 0, and official_runs >= 1"
                .to_string(),
        ));
    }
    let mut data = json!({
        "tree": tree,
        "lineage": lineage,
        "evaluator_id": evaluator_id,
        "mean": predicted_mean,
        "error": error,
        "official_mean": official_mean,
        "official_runs": official_runs,
        "conditions": conditions,
    });
    if let Some(obj) = data.as_object_mut() {
        if let Some(cal) = calibration_id {
            obj.insert("calibration".to_string(), Value::String(cal.to_string()));
        }
        if let Some(rel) = release_id {
            obj.insert("release".to_string(), Value::String(rel.to_string()));
        }
    }
    let ev = ledger.append("prediction.recorded", by, data)?;
    Ok(ev.seq)
}

/// Rebuilds the running table of local prediction vs official result from `events.jsonl`.
pub fn load_prediction_table(ledger: &Ledger) -> Result<PredictionTable> {
    let events = ledger.all_events()?;
    let mut by_key: BTreeMap<(String, Option<String>), PredictionRow> = BTreeMap::new();

    for ev in events {
        if ev.event_type != "prediction.recorded" {
            continue;
        }
        let d = &ev.data;
        let Some(tree) = d.get("tree").and_then(Value::as_str) else {
            continue;
        };
        let Some(lineage) = d.get("lineage").and_then(Value::as_str) else {
            continue;
        };
        let Some(evaluator_id) = d.get("evaluator_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(mean) = d.get("mean").and_then(Value::as_f64) else {
            continue;
        };
        let Some(error) = d.get("error").and_then(Value::as_f64) else {
            continue;
        };

        let release = d.get("release").and_then(Value::as_str).map(String::from);
        let calibration = d
            .get("calibration")
            .and_then(Value::as_str)
            .map(String::from);
        let official_mean = d.get("official_mean").and_then(Value::as_f64);
        let official_runs = d
            .get("official_runs")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let conditions = d.get("conditions").cloned();

        let key = (tree.to_string(), release.clone());
        match by_key.get_mut(&key) {
            Some(existing) if official_mean.is_some() => {
                existing.official_mean = official_mean;
                existing.official_runs = official_runs;
                existing.conditions = conditions;
                existing.result_at = Some(ev.ts.clone());
            }
            Some(existing) if existing.official_mean.is_some() => {
                // Preserve completed row: do not overwrite with a later incomplete prediction.
            }
            _ => {
                by_key.insert(
                    key,
                    PredictionRow {
                        tree: tree.to_string(),
                        lineage: lineage.to_string(),
                        evaluator_id: evaluator_id.to_string(),
                        predicted_mean: mean,
                        error,
                        calibration,
                        release,
                        official_mean,
                        official_runs,
                        conditions,
                        predicted_at: ev.ts.clone(),
                        result_at: if official_mean.is_some() {
                            Some(ev.ts.clone())
                        } else {
                            None
                        },
                        event_seq: ev.seq,
                    },
                );
            }
        }
    }

    let mut rows: Vec<PredictionRow> = by_key.into_values().collect();
    rows.sort_by_key(|r| r.event_seq);

    let mut completed_count = 0usize;
    let mut covered_count = 0usize;
    let mut misses_count = 0usize;
    for r in &rows {
        if let Some(within) = r.within_90_interval() {
            completed_count += 1;
            if within {
                covered_count += 1;
            } else {
                misses_count += 1;
            }
        }
    }

    Ok(PredictionTable {
        rows,
        completed_count,
        covered_count,
        misses_count,
    })
}
