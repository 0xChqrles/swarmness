//! Generalised linear relation fitting between metric rungs (`unproven -> proven -> stale`)
//! (`docs/spec/11-goals-and-judges.md` §10.2, `docs/spec/04-measuring-service.md` §17.5, M5-T18).
//!
//! Strictly pure: takes `now_s` and `judge_version` as explicit arguments (no clock access).

use crate::agreement::{binomial_p_value_ge, J09_ALPHA};
use crate::math::{exact_mean, exact_sum};
use serde::{Deserialize, Serialize};

/// Default minimum number of pre-predicted actions required before a relation can be `Proven`
/// (`11-goals-and-judges.md` §10.2).
pub const DEFAULT_RELATION_MIN_POINTS: usize = 20;

/// Normal 90% two-sided quantile (`z_0.95 = 1.645`, matching Spec 04 §13.2 / M3-T01).
const Z_90: f64 = 1.645;

/// Minimum LOO 90% prediction-interval coverage matching M3-T01 (at least 4 of 5 = 80%).
const MIN_LOO_COVERAGE: f64 = 0.80;

/// Lifecycle state of a relation between two metric rungs (`11-goals-and-judges.md` §10.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelationState {
    Unproven,
    Proven,
    Stale,
}

impl RelationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unproven => "unproven",
            Self::Proven => "proven",
            Self::Stale => "stale",
        }
    }
}

/// One paired observation `(x, y)` feeding a relation fit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelationPoint {
    /// Lower-rung metric value (e.g. `local` predicted metric).
    pub x: f64,
    /// Higher-rung metric value (e.g. `leading` or `outcome` observed metric).
    pub y: f64,
    /// Timestamp in seconds when this observation was recorded (pure input data).
    pub timestamp_s: i64,
    /// Judge version active when this observation was recorded.
    pub judge_version: u64,
    /// Optional pre-reading prediction stored before the observation arrived (`prediction.recorded`).
    #[serde(default)]
    pub predicted_y: Option<f64>,
    /// Optional pre-reading 90% interval half-width stored before the observation arrived.
    #[serde(default)]
    pub predicted_half_width: Option<f64>,
}

/// Output of [`fit_relation`] / [`fit_relation_with_min_points`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelationFit {
    pub state: RelationState,
    pub slope: f64,
    pub intercept: f64,
    pub slope_se: f64,
    /// Residual standard deviation `sqrt(SSE / (n - 2))`.
    pub residual: f64,
    pub x_mean: f64,
    pub sxx: f64,
    pub points: usize,
    pub sign_calls_right: usize,
    pub sign_calls_total: usize,
    pub sign_p_value: f64,
    pub loo_hits: usize,
    pub loo_total: usize,
    pub recent_misses: usize,
    pub stale_reason: Option<String>,
}

impl RelationFit {
    /// Predict `y` and its 90% prediction interval half-width at a new lower-rung value `x`.
    pub fn predict_interval_90(&self, x: f64) -> (f64, f64) {
        let y_hat = self.intercept + self.slope * x;
        if self.points < 3 || self.sxx <= 0.0 || !self.residual.is_finite() {
            return (y_hat, 0.0);
        }
        let leverage = 1.0 + 1.0 / (self.points as f64) + ((x - self.x_mean).powi(2)) / self.sxx;
        let hw = Z_90 * self.residual * leverage.sqrt();
        (y_hat, hw)
    }
}

struct OlsResult {
    slope: f64,
    intercept: f64,
    slope_se: f64,
    residual: f64,
    x_mean: f64,
    y_mean: f64,
    sxx: f64,
}

fn fit_ols(xs: &[f64], ys: &[f64]) -> Option<OlsResult> {
    let n = xs.len();
    if n < 2 || n != ys.len() {
        return None;
    }
    let x_mean = exact_mean(xs)?;
    let y_mean = exact_mean(ys)?;

    let dx_sq: Vec<f64> = xs.iter().map(|&x| (x - x_mean) * (x - x_mean)).collect();
    let dx_dy: Vec<f64> = xs
        .iter()
        .zip(ys.iter())
        .map(|(&x, &y)| (x - x_mean) * (y - y_mean))
        .collect();
    let sxx = exact_sum(&dx_sq);
    let sxy = exact_sum(&dx_dy);

    let (slope, intercept) = if sxx > 0.0 {
        let b = sxy / sxx;
        (b, y_mean - b * x_mean)
    } else {
        (0.0, y_mean)
    };

    let sq_res: Vec<f64> = xs
        .iter()
        .zip(ys.iter())
        .map(|(&x, &y)| {
            let e = y - (intercept + slope * x);
            e * e
        })
        .collect();
    let sse = exact_sum(&sq_res);
    let residual = if n > 2 {
        (sse / ((n - 2) as f64)).max(0.0).sqrt()
    } else {
        0.0
    };
    let slope_se = if n > 2 && sxx > 0.0 {
        residual / sxx.sqrt()
    } else {
        0.0
    };

    Some(OlsResult {
        slope,
        intercept,
        slope_se,
        residual,
        x_mean,
        y_mean,
        sxx,
    })
}

/// Fit a linear relation with the spec default `min_points = 20` (`11-goals-and-judges.md` §10.2).
pub fn fit_relation(
    points: &[RelationPoint],
    max_age_s: i64,
    now_s: i64,
    judge_version: u64,
) -> RelationFit {
    fit_relation_with_min_points(
        points,
        DEFAULT_RELATION_MIN_POINTS,
        max_age_s,
        now_s,
        judge_version,
    )
}

/// Fit a linear relation with configurable `min_points` (`11-goals-and-judges.md` §10.2, M5-T18).
///
/// State rules:
/// - `Stale`: if any point belongs to an older `judge_version`, OR if `now_s - latest_timestamp_s > max_age_s`
///   (when `max_age_s > 0`), OR if more than 1 of the last 5 predictions missed its 90% interval.
/// - `Proven`: when `points.len() >= min_points`, leave-one-out 90% prediction intervals hold on at least
///   80% of points (matching M3-T01's 4 of 5), and sign calls beat a fair coin at 5% one-sided
///   (e.g. >= 15 of 20).
/// - `Unproven`: otherwise.
pub fn fit_relation_with_min_points(
    points: &[RelationPoint],
    min_points: usize,
    max_age_s: i64,
    now_s: i64,
    judge_version: u64,
) -> RelationFit {
    let valid: Vec<&RelationPoint> = points
        .iter()
        .filter(|p| p.x.is_finite() && p.y.is_finite())
        .collect();
    let n = valid.len();

    if n == 0 {
        return RelationFit {
            state: RelationState::Unproven,
            slope: 0.0,
            intercept: 0.0,
            slope_se: 0.0,
            residual: 0.0,
            x_mean: 0.0,
            sxx: 0.0,
            points: 0,
            sign_calls_right: 0,
            sign_calls_total: 0,
            sign_p_value: 1.0,
            loo_hits: 0,
            loo_total: 0,
            recent_misses: 0,
            stale_reason: None,
        };
    }

    let xs: Vec<f64> = valid.iter().map(|p| p.x).collect();
    let ys: Vec<f64> = valid.iter().map(|p| p.y).collect();
    let ols = fit_ols(&xs, &ys);
    let (slope, intercept, slope_se, residual, x_mean, sxx) = match ols {
        Some(o) => (
            o.slope,
            o.intercept,
            o.slope_se,
            o.residual,
            o.x_mean,
            o.sxx,
        ),
        None => (0.0, ys[0], 0.0, 0.0, xs[0], 0.0),
    };

    // 1. Check judge version mismatch and max age.
    let version_stale = valid.iter().any(|p| p.judge_version != judge_version);
    let latest_ts = valid.iter().map(|p| p.timestamp_s).max().unwrap_or(now_s);
    let age_stale = max_age_s > 0 && now_s.saturating_sub(latest_ts) > max_age_s;

    // 2. Check last-5 prediction misses (using stored pre-reading predictions if present,
    //    or sequential prefix fits when `n > min_points` and stored predictions are absent).
    let recent_misses = count_recent_prediction_misses(&valid, min_points);
    let miss_stale = recent_misses > 1;

    // 3. Leave-one-out 90% interval & sign-call binomial check.
    let mut loo_hits = 0usize;
    let mut loo_total = 0usize;
    let mut sign_calls_right = 0usize;
    let mut sign_calls_total = 0usize;

    if n >= 4 && sxx > 0.0 {
        let mut sub_x = Vec::with_capacity(n - 1);
        let mut sub_y = Vec::with_capacity(n - 1);

        for i in 0..n {
            sub_x.clear();
            sub_y.clear();
            for j in 0..n {
                if j != i {
                    sub_x.push(xs[j]);
                    sub_y.push(ys[j]);
                }
            }
            if let Some(sub) = fit_ols(&sub_x, &sub_y) {
                let y_hat = sub.intercept + sub.slope * xs[i];
                let leverage = if sub.sxx > 0.0 {
                    1.0 + 1.0 / ((n - 1) as f64) + ((xs[i] - sub.x_mean).powi(2)) / sub.sxx
                } else {
                    1.0 + 1.0 / ((n - 1) as f64)
                };
                let hw = Z_90 * sub.residual * leverage.sqrt();
                let err = (ys[i] - y_hat).abs();
                loo_total += 1;
                if err <= hw + 1e-9 {
                    loo_hits += 1;
                }

                // Sign call of difference from the LOO higher-rung mean.
                let actual_diff = ys[i] - sub.y_mean;
                let pred_diff = y_hat - sub.y_mean;
                if actual_diff.abs() > 1e-12 {
                    sign_calls_total += 1;
                    if actual_diff * pred_diff > 0.0 {
                        sign_calls_right += 1;
                    }
                }
            }
        }
    }

    let sign_p_value = if sign_calls_total > 0 {
        binomial_p_value_ge(sign_calls_right, sign_calls_total, 0.5)
    } else {
        1.0
    };

    let loo_ok =
        loo_total > 0 && ((loo_hits as f64) / (loo_total as f64) + 1e-12 >= MIN_LOO_COVERAGE);
    let sign_ok = sign_calls_total > 0 && sign_p_value < J09_ALPHA;

    let (state, stale_reason) = if version_stale {
        (
            RelationState::Stale,
            Some(format!("judge version changed (expected {judge_version})")),
        )
    } else if age_stale {
        (
            RelationState::Stale,
            Some(format!(
                "relation age {}s exceeds max_age_s {}s",
                now_s.saturating_sub(latest_ts),
                max_age_s
            )),
        )
    } else if miss_stale {
        (
            RelationState::Stale,
            Some(format!(
                "{recent_misses} of last 5 predictions missed their 90% interval"
            )),
        )
    } else if n >= min_points && loo_ok && sign_ok {
        (RelationState::Proven, None)
    } else {
        (RelationState::Unproven, None)
    };

    RelationFit {
        state,
        slope,
        intercept,
        slope_se,
        residual,
        x_mean,
        sxx,
        points: n,
        sign_calls_right,
        sign_calls_total,
        sign_p_value,
        loo_hits,
        loo_total,
        recent_misses,
        stale_reason,
    }
}

fn count_recent_prediction_misses(valid: &[&RelationPoint], min_points: usize) -> usize {
    let n = valid.len();
    if n == 0 {
        return 0;
    }

    // Always sort chronologically with a deterministic total-order tie-breaker so the
    // relation fit is strictly permutation-invariant regardless of input order.
    let mut ordered: Vec<&RelationPoint> = valid.to_vec();
    ordered.sort_by(|a, b| {
        a.timestamp_s
            .cmp(&b.timestamp_s)
            .then_with(|| a.judge_version.cmp(&b.judge_version))
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.y.total_cmp(&b.y))
            .then_with(|| {
                a.predicted_y
                    .unwrap_or(f64::NEG_INFINITY)
                    .total_cmp(&b.predicted_y.unwrap_or(f64::NEG_INFINITY))
            })
            .then_with(|| {
                a.predicted_half_width
                    .unwrap_or(f64::NEG_INFINITY)
                    .total_cmp(&b.predicted_half_width.unwrap_or(f64::NEG_INFINITY))
            })
    });

    let window_start = n.saturating_sub(5);
    let last_five = &ordered[window_start..];

    // If any of the last 5 chronological points carries an explicit pre-recorded prediction, use those.
    let explicit_count = last_five
        .iter()
        .filter(|p| p.predicted_y.is_some() && p.predicted_half_width.is_some())
        .count();
    if explicit_count > 0 {
        return last_five
            .iter()
            .filter(|p| match (p.predicted_y, p.predicted_half_width) {
                (Some(py), Some(hw)) if py.is_finite() && hw.is_finite() => {
                    (p.y - py).abs() > hw.max(0.0) + 1e-9
                }
                _ => false,
            })
            .count();
    }

    // Otherwise, when we have past `min_points` observations (i.e. post-proven monitoring),
    // evaluate each of the last up to 5 points against the model fitted strictly on prior points.
    if n <= min_points || min_points < 4 {
        return 0;
    }

    let check_start = n.saturating_sub(5).max(min_points);
    let mut misses = 0usize;
    for i in check_start..n {
        let prefix_x: Vec<f64> = ordered[..i].iter().map(|p| p.x).collect();
        let prefix_y: Vec<f64> = ordered[..i].iter().map(|p| p.y).collect();
        if let Some(sub) = fit_ols(&prefix_x, &prefix_y) {
            let p = ordered[i];
            let y_hat = sub.intercept + sub.slope * p.x;
            let leverage = if sub.sxx > 0.0 {
                1.0 + 1.0 / (i as f64) + ((p.x - sub.x_mean).powi(2)) / sub.sxx
            } else {
                1.0 + 1.0 / (i as f64)
            };
            let hw = Z_90 * sub.residual * leverage.sqrt();
            if (p.y - y_hat).abs() > hw + 1e-9 {
                misses += 1;
            }
        }
    }
    misses
}
