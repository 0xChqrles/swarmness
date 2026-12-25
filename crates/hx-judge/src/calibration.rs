//! Calibration panel math (D23, Spec 04 §13) and `hx chance` probability math
//! (Spec 04 §14, Spec 08 §6, M0-09, M0-T05, M0-T11).

use crate::math::{
    exact_mean, exact_sample_sd, expect_standard_normal, expect_standard_normal_refined, normal_cdf,
};
use serde::{Deserialize, Serialize};
use std::fmt;

// ---------------------------------------------------------------------------
// Calibration Panel (Spec 04 §13.1)
// ---------------------------------------------------------------------------

/// Input data for one public panel tree belonging to a lineage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PanelTreeInput {
    pub tree_id: String,
    pub series_id: Option<String>,
    /// Official scores of this tree taken in like conditions (must have `>= 2`).
    pub official_scores: Vec<f64>,
    /// Local mean on the evaluator's reference scale: `level(B) + D_t`.
    pub local_mean: f64,
    /// Number of local jobs behind `local_mean` (must be `>= 2`).
    pub local_jobs: usize,
}

/// Computed per-tree summary inside a [`CalibrationRecord`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationTreeSummary {
    pub tree_id: String,
    pub series_id: Option<String>,
    pub local_mean: f64,
    pub official_mean: f64,
    /// `offset_t = local_t - official_t` (positive: our card reads high).
    pub offset: f64,
    pub official_runs: usize,
    pub local_jobs: usize,
    /// Measurement uncertainty variance `u_t^2 = s_official^2 / k_t + job_error^2 / n_t`.
    pub measurement_var: f64,
}

/// Stored calibration record for one `(lineage, evaluator_id)` pair (Spec 04 §13.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationRecord {
    pub lineage: String,
    pub evaluator_id: String,
    pub local_mean: f64,
    pub official_mean: f64,
    /// Mean of `offset_t = local_t - official_t` across panel trees.
    pub offset: f64,
    /// `error_L = sqrt(1 + 1/n_L) * max(sd(offset_t), sqrt(mean(u_t^2)))`, always `> 0`.
    pub error: f64,
    pub offset_sd: f64,
    pub measurement_floor: f64,
    pub trees: Vec<CalibrationTreeSummary>,
}

/// Errors returned by [`compute_calibration`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CalibrationError {
    TooFewTrees {
        found: usize,
        required: usize,
    },
    TooFewOfficialScores {
        tree_id: String,
        found: usize,
        required: usize,
    },
    TooFewLocalJobs {
        tree_id: String,
        found: usize,
        required: usize,
    },
    InvalidParameter {
        detail: String,
    },
    NonPositiveError,
}

impl fmt::Display for CalibrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewTrees { found, required } => {
                write!(f, "need at least {required} panel trees, found {found}")
            }
            Self::TooFewOfficialScores {
                tree_id,
                found,
                required,
            } => write!(
                f,
                "panel tree {tree_id} has {found} official scores, need at least {required}"
            ),
            Self::TooFewLocalJobs {
                tree_id,
                found,
                required,
            } => write!(
                f,
                "panel tree {tree_id} has {found} local jobs, need at least {required}"
            ),
            Self::InvalidParameter { detail } => write!(f, "invalid parameter: {detail}"),
            Self::NonPositiveError => {
                write!(f, "computed calibration uncertainty must be > 0")
            }
        }
    }
}

impl std::error::Error for CalibrationError {}

/// Compute the lineage calibration offset and uncertainty on an evaluator (Spec 04 §13.1).
///
/// Enforces:
/// - at least 2 panel trees for the lineage,
/// - at least 2 official scores and at least 2 local jobs per tree,
/// - `offset = local - official` (positive means our card reads high),
/// - `error = sqrt(1 + 1/n_L) * max(sd(offset_t), sqrt(mean(u_t^2))) > 0`.
pub fn compute_calibration(
    lineage: &str,
    evaluator_id: &str,
    trees: &[PanelTreeInput],
    s_official: f64,
    job_error: f64,
) -> Result<CalibrationRecord, CalibrationError> {
    if lineage.trim().is_empty() {
        return Err(CalibrationError::InvalidParameter {
            detail: "lineage must not be empty".to_string(),
        });
    }
    if evaluator_id.trim().is_empty() {
        return Err(CalibrationError::InvalidParameter {
            detail: "evaluator_id must not be empty".to_string(),
        });
    }
    if !s_official.is_finite() || s_official < 0.0 {
        return Err(CalibrationError::InvalidParameter {
            detail: "s_official must be finite and >= 0".to_string(),
        });
    }
    if !job_error.is_finite() || job_error < 0.0 {
        return Err(CalibrationError::InvalidParameter {
            detail: "job_error must be finite and >= 0".to_string(),
        });
    }
    if trees.len() < 2 {
        return Err(CalibrationError::TooFewTrees {
            found: trees.len(),
            required: 2,
        });
    }

    // Sort canonically by tree_id so output is invariant to input ordering.
    let mut ordered_trees: Vec<&PanelTreeInput> = trees.iter().collect();
    ordered_trees.sort_by(|a, b| a.tree_id.cmp(&b.tree_id));

    let mut summaries = Vec::with_capacity(ordered_trees.len());
    let mut local_means = Vec::with_capacity(ordered_trees.len());
    let mut official_means = Vec::with_capacity(ordered_trees.len());
    let mut offsets = Vec::with_capacity(ordered_trees.len());
    let mut u_sq_values = Vec::with_capacity(ordered_trees.len());

    for tree in ordered_trees {
        if tree.official_scores.len() < 2 {
            return Err(CalibrationError::TooFewOfficialScores {
                tree_id: tree.tree_id.clone(),
                found: tree.official_scores.len(),
                required: 2,
            });
        }
        if tree.local_jobs < 2 {
            return Err(CalibrationError::TooFewLocalJobs {
                tree_id: tree.tree_id.clone(),
                found: tree.local_jobs,
                required: 2,
            });
        }
        if !tree.local_mean.is_finite() || tree.official_scores.iter().any(|s| !s.is_finite()) {
            return Err(CalibrationError::InvalidParameter {
                detail: format!("non-finite score on panel tree {}", tree.tree_id),
            });
        }

        let official_t = exact_mean(&tree.official_scores).expect("len >= 2");
        let offset_t = tree.local_mean - official_t;
        let k_t = tree.official_scores.len() as f64;
        let n_t = tree.local_jobs as f64;
        let u_t_sq = (s_official * s_official) / k_t + (job_error * job_error) / n_t;

        local_means.push(tree.local_mean);
        official_means.push(official_t);
        offsets.push(offset_t);
        u_sq_values.push(u_t_sq);

        summaries.push(CalibrationTreeSummary {
            tree_id: tree.tree_id.clone(),
            series_id: tree.series_id.clone(),
            local_mean: tree.local_mean,
            official_mean: official_t,
            offset: offset_t,
            official_runs: tree.official_scores.len(),
            local_jobs: tree.local_jobs,
            measurement_var: u_t_sq,
        });
    }

    let n_l = summaries.len() as f64;
    let local_mean = exact_mean(&local_means).expect("len >= 2");
    let official_mean = exact_mean(&official_means).expect("len >= 2");
    let offset = exact_mean(&offsets).expect("len >= 2");
    let Some(offset_sd) = exact_sample_sd(&offsets) else {
        return Err(CalibrationError::InvalidParameter {
            detail: "non-finite offset standard deviation".to_string(),
        });
    };
    let mean_u_sq = exact_mean(&u_sq_values).expect("len >= 2");
    if !mean_u_sq.is_finite() {
        return Err(CalibrationError::InvalidParameter {
            detail: "non-finite measurement variance".to_string(),
        });
    }
    let measurement_floor = mean_u_sq.max(0.0).sqrt();
    let error = (1.0 + 1.0 / n_l).sqrt() * offset_sd.max(measurement_floor);

    if !error.is_finite() || error <= 0.0 {
        return Err(CalibrationError::NonPositiveError);
    }

    Ok(CalibrationRecord {
        lineage: lineage.to_string(),
        evaluator_id: evaluator_id.to_string(),
        local_mean,
        official_mean,
        offset,
        error,
        offset_sd,
        measurement_floor,
        trees: summaries,
    })
}

fn norm3(a: f64, b: f64, c: f64) -> f64 {
    let m = a.abs().max(b.abs()).max(c.abs());
    if m == 0.0 || !m.is_finite() {
        return m;
    }
    let ra = a / m;
    let rb = b / m;
    let rc = c / m;
    m * (ra * ra + rb * rb + rc * rc).sqrt()
}

fn pow_usize(base: f64, exp: usize) -> f64 {
    if exp == 0 {
        return 1.0;
    }
    if exp <= i32::MAX as usize {
        base.powi(exp as i32)
    } else if base == 0.0 {
        0.0
    } else if base == 1.0 {
        1.0
    } else {
        base.powf(exp as f64)
    }
}

/// 90% prediction interval for a tree's official mean (Spec 04 §13.2, M3-T01):
/// `prediction +/- 1.645 * sqrt(error_L^2 + s_local^2 + s_official^2 / k)`.
pub fn prediction_interval_90(
    predicted_mean: f64,
    s_offset: f64,
    s_local: f64,
    s_official: f64,
    official_runs_k: usize,
) -> (f64, f64) {
    let k = (official_runs_k.max(1)) as f64;
    let total_sd = norm3(s_offset, s_local, s_official / k.sqrt());
    let half = 1.645 * total_sd;
    (predicted_mean - half, predicted_mean + half)
}

// ---------------------------------------------------------------------------
// `hx chance` Probability Math (Spec 04 §14, Spec 08 §6)
// ---------------------------------------------------------------------------

/// Live bar and promotion step returned by the pack's `official read`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LiveBar {
    pub bar: f64,
    pub step: f64,
}

impl LiveBar {
    pub fn pass_mark(self) -> f64 {
        self.bar + self.step
    }
}

/// Pure probability calculation output from [`compute_chance`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ChanceOutput {
    pub m: f64,
    pub bar: f64,
    pub step: f64,
    pub pass_mark: f64,
    pub margin: f64,
    pub s_official: f64,
    pub s_offset: f64,
    pub s_local: f64,
    pub combined_spread: f64,
    pub b: f64,
    pub exclusive_runs: usize,
    /// Probability that one official run passes (`k = 1`).
    pub chance_one_run: f64,
    /// Probability that at least one of `exclusive_runs` passes (`P_k`).
    pub chance: f64,
    /// Margin over `pass_mark` needed for an 80% chance with `exclusive_runs` runs.
    /// `None` if an 80% chance is unreachable (e.g. `1 - b^k < 0.8` when `k = 1` and `b > 0.2`).
    pub margin_for_80_pct: Option<f64>,
}

/// Compute the chance that at least one of `exclusive_runs` official runs passes
/// `pass_mark = bar + step` (Spec 04 §14, Spec 08 §6.1).
///
/// - For `exclusive_runs == 1`:
///   `P_1 = (1 - b) * Phi((m - (bar + step)) / sqrt(s_official^2 + s_offset^2 + s_local^2))`
/// - For `exclusive_runs == k > 1`:
///   `P_k = E_{z ~ N(0, s_offset^2 + s_local^2)} [ 1 - (1 - (1 - b) * Phi((m - (bar + step) + z) / s_official))^k ]`
#[allow(clippy::too_many_arguments)]
pub fn compute_chance(
    m: f64,
    bar: f64,
    step: f64,
    s_official: f64,
    s_offset: f64,
    s_local: f64,
    b: f64,
    exclusive_runs: usize,
) -> ChanceOutput {
    let pass_mark = bar + step;
    let margin = m - pass_mark;
    let k = exclusive_runs.max(1);
    let combined_spread = norm3(s_official, s_offset, s_local);

    let chance_one_run = chance_at_margin(margin, s_official, s_offset, s_local, b, 1);
    let chance = if k == 1 {
        chance_one_run
    } else {
        chance_at_margin(margin, s_official, s_offset, s_local, b, k)
    };

    let margin_for_80_pct = solve_margin_for_target(0.80, s_official, s_offset, s_local, b, k);

    ChanceOutput {
        m,
        bar,
        step,
        pass_mark,
        margin,
        s_official,
        s_offset,
        s_local,
        combined_spread,
        b,
        exclusive_runs: k,
        chance_one_run,
        chance,
        margin_for_80_pct,
    }
}

fn chance_at_margin(
    margin: f64,
    s_official: f64,
    s_offset: f64,
    s_local: f64,
    b: f64,
    k: usize,
) -> f64 {
    let good = (1.0 - b).clamp(0.0, 1.0);
    let s_shared = s_offset.hypot(s_local);
    let combined = norm3(s_official, s_offset, s_local);

    if k == 1 {
        let p_norm = if combined == 0.0 {
            step_cdf(margin)
        } else {
            normal_cdf(margin / combined)
        };
        return (good * p_norm).clamp(0.0, 1.0);
    }

    if s_shared == 0.0 {
        let p_single = if s_official == 0.0 {
            good * step_cdf(margin)
        } else {
            good * normal_cdf(margin / s_official)
        };
        return (1.0 - pow_usize(1.0 - p_single, k)).clamp(0.0, 1.0);
    }

    if s_official == 0.0 {
        // Without official run noise, either all runs pass the bar (when margin + z > 0)
        // with per-run good probability (1 - b), or none pass.
        let p_above = normal_cdf(margin / s_shared);
        let p_at_least_one_good = 1.0 - pow_usize(1.0 - good, k);
        return (p_above * p_at_least_one_good).clamp(0.0, 1.0);
    }

    let integrand = |u: f64| {
        let z = s_shared * u;
        let p_run = good * normal_cdf((margin + z) / s_official);
        1.0 - pow_usize(1.0 - p_run, k)
    };

    let val = if s_official < 0.2 * s_shared {
        let center = -margin / s_shared;
        let width = s_official / s_shared;
        let half_win = 12.0 * width;
        if !center.is_finite() || (center - half_win) == (center + half_win) {
            // Transition is narrower than f64 ULP at `center`: exact step-function limit.
            let p_above = normal_cdf(margin / s_shared);
            let p_at_least_one_good = 1.0 - pow_usize(1.0 - good, k);
            p_above * p_at_least_one_good
        } else {
            expect_standard_normal_refined(center, width, integrand)
        }
    } else {
        expect_standard_normal(integrand)
    };
    val.clamp(0.0, 1.0)
}

fn step_cdf(x: f64) -> f64 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        0.0
    } else {
        0.5
    }
}

/// Invert `margin -> chance_at_margin` monotonically by bisection to `< 1e-12`.
fn solve_margin_for_target(
    target: f64,
    s_official: f64,
    s_offset: f64,
    s_local: f64,
    b: f64,
    k: usize,
) -> Option<f64> {
    if !target.is_finite()
        || !s_official.is_finite()
        || s_official < 0.0
        || !s_offset.is_finite()
        || s_offset < 0.0
        || !s_local.is_finite()
        || s_local < 0.0
        || !b.is_finite()
    {
        return None;
    }
    let max_achievable = 1.0 - pow_usize(b.clamp(0.0, 1.0), k);
    if target <= 0.0 || target >= max_achievable {
        return None;
    }
    let scale = norm3(s_official, s_offset, s_local);
    if !scale.is_finite() {
        return None;
    }
    if scale == 0.0 {
        return Some(0.0);
    }

    const MAX_BRACKET_ITERS: usize = 64;
    let mut lo = -12.0 * scale;
    let mut hi = 12.0 * scale;
    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    let mut iters = 0usize;
    while chance_at_margin(lo, s_official, s_offset, s_local, b, k) > target {
        lo *= 2.0;
        iters += 1;
        if !lo.is_finite() || iters >= MAX_BRACKET_ITERS {
            return None;
        }
    }
    let mut iters = 0usize;
    while chance_at_margin(hi, s_official, s_offset, s_local, b, k) < target {
        hi *= 2.0;
        iters += 1;
        if !hi.is_finite() || iters >= MAX_BRACKET_ITERS {
            return None;
        }
    }
    for _ in 0..80 {
        let mid = lo + 0.5 * (hi - lo);
        if !mid.is_finite() {
            return None;
        }
        if chance_at_margin(mid, s_official, s_offset, s_local, b, k) < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let ans = lo + 0.5 * (hi - lo);
    ans.is_finite().then_some(ans)
}

// ---------------------------------------------------------------------------
// Tree-Level Gate for `hx chance <tree>` (M0-T05, M0-T11)
// ---------------------------------------------------------------------------

/// Refusal reason returned by [`evaluate_chance_for_tree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ChanceRefusal {
    /// M0-T05: tree holds a commit or binary marked non-exact for ever as a ceiling arm.
    MarkedCeiling { tree_id: String },
    /// Pack has no official evaluator configured.
    NoOfficialEvaluator,
    /// Live bar/step could not be read through `official read` (stored bar is never used).
    LiveBarUnavailable,
    /// M0-T11 / D23: tree's lineage has no valid calibration on this evaluator.
    UncalibratedLineage { lineage: String },
    /// Invalid numerical parameter (non-finite, negative spread, bad-draw rate outside `[0, 1)`).
    InvalidParameters { detail: String },
}

impl ChanceRefusal {
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::MarkedCeiling { .. } => "marked_ceiling",
            Self::NoOfficialEvaluator => "no_official_evaluator",
            Self::LiveBarUnavailable => "live_bar_unavailable",
            Self::UncalibratedLineage { .. } => "uncalibrated_lineage",
            Self::InvalidParameters { .. } => "invalid_parameters",
        }
    }
}

impl fmt::Display for ChanceRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MarkedCeiling { tree_id } => write!(
                f,
                "refused (marked_ceiling): tree {tree_id} contains a commit/binary marked non-exact for ever"
            ),
            Self::NoOfficialEvaluator => {
                write!(
                    f,
                    "refused (no_official_evaluator): pack has no official evaluator"
                )
            }
            Self::LiveBarUnavailable => write!(
                f,
                "refused (live_bar_unavailable): live bar and step could not be read; a stored bar is never used"
            ),
            Self::UncalibratedLineage { lineage } => write!(
                f,
                "refused (uncalibrated_lineage): lineage '{lineage}' is not calibrated on this evaluator"
            ),
            Self::InvalidParameters { detail } => {
                write!(f, "refused (invalid_parameters): {detail}")
            }
        }
    }
}

impl std::error::Error for ChanceRefusal {}

/// Complete input to [`evaluate_chance_for_tree`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeChanceRequest {
    pub tree_id: String,
    pub lineage: String,
    /// True if any commit or artifact in this tree is permanently marked `never_exact` (ceiling).
    pub marked_ceiling: bool,
    /// True if the pack configures an official evaluator.
    pub has_official_evaluator: bool,
    /// Live bar and promotion step read via `official read`. `None` if unavailable.
    pub live_bar: Option<LiveBar>,
    /// Calibration record for `(lineage, evaluator_id)`. `None` if uncalibrated.
    pub calibration: Option<CalibrationRecord>,
    /// Predicted official mean `m` (parent official mean + measured difference, or
    /// `local_x - offset_L`; riders add nothing).
    pub predicted_mean: f64,
    pub s_official: f64,
    pub s_local: f64,
    pub bad_draw_rate: f64,
    pub exclusive_runs: usize,
}

/// Evaluated chance report for a tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeChanceReport {
    pub tree_id: String,
    pub lineage: String,
    pub evaluator_id: String,
    pub offset: f64,
    pub chance: ChanceOutput,
}

/// Evaluate `hx chance <tree>` enforcing all guards of M0-T05, M0-T11, Spec 04 §14, and Spec 09:
/// 1. Refuses trees marked `marked_ceiling` (M0-T05).
/// 2. Refuses packs without an official evaluator.
/// 3. Refuses when live bar/step is unavailable (never substitutes a stored bar).
/// 4. Refuses uncalibrated lineages (missing calibration, lineage mismatch, `< 2` trees, or `error <= 0`) (M0-T11).
/// 5. Validates numerical parameters and computes `compute_chance`.
pub fn evaluate_chance_for_tree(
    req: &TreeChanceRequest,
) -> Result<TreeChanceReport, ChanceRefusal> {
    if req.marked_ceiling {
        return Err(ChanceRefusal::MarkedCeiling {
            tree_id: req.tree_id.clone(),
        });
    }
    if !req.has_official_evaluator {
        return Err(ChanceRefusal::NoOfficialEvaluator);
    }
    let Some(live_bar) = req.live_bar else {
        return Err(ChanceRefusal::LiveBarUnavailable);
    };
    if !live_bar.bar.is_finite() || !live_bar.step.is_finite() {
        return Err(ChanceRefusal::LiveBarUnavailable);
    }

    let Some(cal) = req.calibration.as_ref() else {
        return Err(ChanceRefusal::UncalibratedLineage {
            lineage: req.lineage.clone(),
        });
    };
    if cal.lineage != req.lineage
        || cal.trees.len() < 2
        || !cal.error.is_finite()
        || cal.error <= 0.0
    {
        return Err(ChanceRefusal::UncalibratedLineage {
            lineage: req.lineage.clone(),
        });
    }

    if !req.predicted_mean.is_finite()
        || !req.s_official.is_finite()
        || req.s_official < 0.0
        || !req.s_local.is_finite()
        || req.s_local < 0.0
        || !req.bad_draw_rate.is_finite()
        || req.bad_draw_rate < 0.0
        || req.bad_draw_rate >= 1.0
        || req.exclusive_runs == 0
    {
        return Err(ChanceRefusal::InvalidParameters {
            detail: "inputs must be finite with non-negative spreads, b in [0, 1), and exclusive_runs >= 1"
                .to_string(),
        });
    }

    let chance = compute_chance(
        req.predicted_mean,
        live_bar.bar,
        live_bar.step,
        req.s_official,
        cal.error,
        req.s_local,
        req.bad_draw_rate,
        req.exclusive_runs,
    );

    Ok(TreeChanceReport {
        tree_id: req.tree_id.clone(),
        lineage: req.lineage.clone(),
        evaluator_id: cal.evaluator_id.clone(),
        offset: cal.offset,
        chance,
    })
}
