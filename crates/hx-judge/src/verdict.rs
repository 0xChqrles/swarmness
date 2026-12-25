//! Pure verdict rule `judge(trials, plan) -> Verdict`, null error bar computation,
//! and D21 null-history freeze check (Spec 04 §8).

use crate::math::{exact_mean, exact_sample_sd};
use crate::types::{
    ArmRole, FreezeCheck, FreezeReason, IgnoredJob, JobErrorEstimate, JobErrorSource, JobState,
    JobSummary, Outcome, TrialInput, Verdict, VerdictPlan,
};
use std::collections::BTreeMap;

/// Compute the per-job error bar from the null history (Spec 04 §8.3, D21).
///
/// - Fewer than 10 null values: `planned` (`planned_job_error`), `spread_provisional = true`.
/// - 10 to 19 null values: `history` (sample SD with divisor `n - 1`), `spread_provisional = true`.
/// - 20 or more null values: `history` (sample SD with divisor `n - 1`), `spread_provisional = false`.
pub fn compute_job_error(null_diffs: &[f64], planned_job_error: f64) -> JobErrorEstimate {
    let null_jobs = null_diffs.len();
    let spread_provisional = null_jobs < 20;
    if null_jobs < 10 {
        JobErrorEstimate {
            job_error: planned_job_error,
            source: JobErrorSource::Planned,
            null_jobs,
            spread_provisional,
        }
    } else {
        let sd = exact_sample_sd(null_diffs).unwrap_or(planned_job_error);
        JobErrorEstimate {
            job_error: sd,
            source: JobErrorSource::History,
            null_jobs,
            spread_provisional,
        }
    }
}

/// Group raw trials by canonical `job_id`, filter out lead-in trials and invalid/faulted jobs,
/// and compute pooled-control `d_j` and null `c_j` per valid `done` job (Spec 04 §8.2).
///
/// Completely invariant to the input order of `trials`.
pub fn summarize_jobs(trials: &[TrialInput]) -> (Vec<JobSummary>, Vec<IgnoredJob>) {
    let mut by_job: BTreeMap<&str, Vec<&TrialInput>> = BTreeMap::new();
    for trial in trials {
        by_job.entry(trial.job_id.as_str()).or_default().push(trial);
    }

    let mut summaries = Vec::new();
    let mut ignored = Vec::new();

    for (job_id, job_trials) in by_job {
        // Check job-level exclusions first (invariant to trial order via canonical checks).
        if let Some(reason) = job_exclusion_reason(&job_trials) {
            ignored.push(IgnoredJob {
                job_id: job_id.to_string(),
                reason,
            });
            continue;
        }

        let mut base_scores = Vec::new();
        let mut copy_scores = Vec::new();
        let mut third_scores = Vec::new();
        let mut has_trace = false;
        let mut has_non_finite = false;

        for trial in &job_trials {
            if trial.lead_in {
                continue;
            }
            if !trial.score.is_finite() {
                has_non_finite = true;
                break;
            }
            match trial.role {
                ArmRole::Base => base_scores.push(trial.score),
                ArmRole::Copy => copy_scores.push(trial.score),
                ArmRole::Candidate | ArmRole::Ceiling | ArmRole::Panel => {
                    third_scores.push(trial.score)
                }
                ArmRole::Trace => {
                    has_trace = true;
                }
            }
        }

        if has_non_finite {
            ignored.push(IgnoredJob {
                job_id: job_id.to_string(),
                reason: "non_finite_score".to_string(),
            });
            continue;
        }
        if has_trace {
            ignored.push(IgnoredJob {
                job_id: job_id.to_string(),
                reason: "trace".to_string(),
            });
            continue;
        }
        if base_scores.is_empty() || copy_scores.is_empty() || third_scores.is_empty() {
            ignored.push(IgnoredJob {
                job_id: job_id.to_string(),
                reason: "incomplete_arms".to_string(),
            });
            continue;
        }

        let base_mean = exact_mean(&base_scores).expect("non-empty base_scores");
        let copy_mean = exact_mean(&copy_scores).expect("non-empty copy_scores");
        let third_mean = exact_mean(&third_scores).expect("non-empty third_scores");

        // Pool base and copy trials directly as the control arm (Spec 04 §8.2).
        let mut control_scores = Vec::with_capacity(base_scores.len() + copy_scores.len());
        control_scores.extend_from_slice(&base_scores);
        control_scores.extend_from_slice(&copy_scores);
        let control_mean = exact_mean(&control_scores).expect("non-empty control_scores");

        summaries.push(JobSummary {
            job_id: job_id.to_string(),
            d: third_mean - control_mean,
            c: copy_mean - base_mean,
            base_mean,
            copy_mean,
            third_mean,
            base_count: base_scores.len(),
            copy_count: copy_scores.len(),
            third_count: third_scores.len(),
        });
    }

    (summaries, ignored)
}

/// Determine whether a job must be ignored, returning a canonical deterministic reason.
fn job_exclusion_reason(job_trials: &[&TrialInput]) -> Option<String> {
    // Prefer an explicit recorded fault (sorted lexicographically if multiple exist).
    let mut faults: Vec<&str> = job_trials
        .iter()
        .filter_map(|t| t.job_fault.as_deref())
        .filter(|s| !s.is_empty())
        .collect();
    if !faults.is_empty() {
        faults.sort_unstable();
        return Some(faults[0].to_string());
    }

    // Any interrupted trial voids the job from entering a verdict (Spec 04 §7).
    if job_trials.iter().any(|t| t.interrupted) {
        return Some("interrupted".to_string());
    }

    // Any non-`done` job state excludes the job (pick minimum enum discriminant for determinism).
    let mut bad_states: Vec<JobState> = job_trials
        .iter()
        .map(|t| t.job_state)
        .filter(|&s| s != JobState::Done)
        .collect();
    if !bad_states.is_empty() {
        bad_states.sort_unstable();
        return Some(bad_states[0].as_str().to_string());
    }

    None
}

/// Core pure look decision shared by [`judge`], simulation, resampling, and backtest.
///
/// Returns `(outcome, reported_mean, reported_se)`.
pub(crate) fn decide_from_diffs(
    diffs: &[f64],
    plan: &VerdictPlan,
) -> (Outcome, Option<f64>, Option<f64>) {
    let n = diffs.len();
    let mut looks = plan.looks.clone();
    looks.sort_unstable();
    looks.dedup();

    let Some(&max_look) = looks.last() else {
        return (Outcome::Continue, None, None);
    };

    // Before first look or strictly between looks: return Continue with no leaked numbers.
    if n == 0 || (n < max_look && !looks.contains(&n)) {
        return (Outcome::Continue, None, None);
    }

    let mean = exact_mean(diffs).expect("n > 0");
    let is_final_look = n >= max_look;

    let raw_outcome = if plan.job_error == 0.0 {
        // Zero-spread deterministic rule (Spec 04 §8.4, M0-06):
        // mean > 0 -> Accepted, mean < 0 -> Worse, mean == 0 -> Level.
        if mean > 0.0 {
            Outcome::Accepted
        } else if mean < 0.0 {
            Outcome::Worse
        } else {
            Outcome::Level
        }
    } else {
        let se = plan.job_error / (n as f64).sqrt();
        if mean >= plan.accept_se * se {
            Outcome::Accepted
        } else if mean <= -plan.worse_se * se {
            Outcome::Worse
        } else if !is_final_look {
            if mean <= 0.0 {
                Outcome::Stopped
            } else {
                Outcome::Continue
            }
        } else if mean + plan.accept_se * se < plan.smallest_gain {
            Outcome::Level
        } else {
            Outcome::Unresolved
        }
    };

    let se = plan.job_error / (n as f64).sqrt();

    // Spec 04 §8.4 & §8.6: if blind_spot is set and outcome is stopped, level, or unresolved,
    // the outcome becomes rider. Accepted and worse stay as they are; continue stays continue.
    let final_outcome = if plan.blind_spot.is_some()
        && matches!(
            raw_outcome,
            Outcome::Stopped | Outcome::Level | Outcome::Unresolved
        ) {
        Outcome::Rider
    } else {
        raw_outcome
    };

    (final_outcome, Some(mean), Some(se))
}

/// Pure verdict rule `judge(trials, plan) -> Verdict` (Spec 04 §8).
///
/// Guarantees:
/// - 100% pure: no clock, no file I/O, no network, no RNG, no mutable global state.
/// - Deterministic and strictly invariant to the order of `trials` and call history.
/// - Excludes lead-in trials, interrupted runs, trace jobs, and void/faulted/non-`done` jobs.
/// - Pools `base` and `copy` as control (`d_j = mean(third) - mean(base + copy)`).
/// - Leaks no mean or standard error before the first look or between scheduled looks.
/// - Always sets `spread_provisional = plan.null_jobs < 20`.
pub fn judge(trials: &[TrialInput], plan: &VerdictPlan) -> Verdict {
    let (summaries, ignored_jobs) = summarize_jobs(trials);
    let diffs: Vec<f64> = summaries.iter().map(|s| s.d).collect();
    let jobs: Vec<String> = summaries.iter().map(|s| s.job_id.clone()).collect();

    let (outcome, mean, se) = decide_from_diffs(&diffs, plan);
    let spread_provisional = plan.null_jobs < 20;
    let mut normalized_plan = plan.clone();
    normalized_plan.spread_provisional = spread_provisional;

    Verdict {
        outcome,
        mean,
        se,
        jobs,
        ignored_jobs,
        spread_provisional,
        plan: normalized_plan,
    }
}

/// Check whether acceptances must freeze based on the last 10 values of the null history
/// (D21, Spec 04 §8.10).
///
/// Freezes when `null_diffs.len() >= 10` and the last 10 copies have:
/// - (a) `|mean(c)| > 2.0 * planned_job_error / sqrt(10)`, OR
/// - (b) sample `sd(c) > 1.5 * planned_job_error`.
pub fn check_null_freeze(null_diffs: &[f64], planned_job_error: f64) -> FreezeCheck {
    const WINDOW: usize = 10;
    if null_diffs.len() < WINDOW {
        let null_mean = exact_mean(null_diffs);
        let null_spread = exact_sample_sd(null_diffs);
        let null_se = if null_diffs.is_empty() {
            None
        } else {
            Some(planned_job_error / (null_diffs.len() as f64).sqrt())
        };
        return FreezeCheck {
            frozen: false,
            reason: None,
            window_len: null_diffs.len(),
            null_mean,
            null_se,
            null_spread,
            mean_threshold: None,
            spread_threshold: None,
        };
    }

    let window = &null_diffs[null_diffs.len() - WINDOW..];
    let null_mean = exact_mean(window).expect("window has 10 elements");
    let null_spread = exact_sample_sd(window).expect("window has 10 elements");
    let null_se = planned_job_error / (WINDOW as f64).sqrt();
    let mean_threshold = 2.0 * null_se;
    let spread_threshold = 1.5 * planned_job_error;

    let mean_tripped = null_mean.abs() > mean_threshold;
    let spread_tripped = null_spread > spread_threshold;

    let (frozen, reason) = match (mean_tripped, spread_tripped) {
        (true, true) => (true, Some(FreezeReason::MeanAndSpread)),
        (true, false) => (true, Some(FreezeReason::Mean)),
        (false, true) => (true, Some(FreezeReason::Spread)),
        (false, false) => (false, None),
    };

    FreezeCheck {
        frozen,
        reason,
        window_len: WINDOW,
        null_mean: Some(null_mean),
        null_se: Some(null_se),
        null_spread: Some(null_spread),
        mean_threshold: Some(mean_threshold),
        spread_threshold: Some(spread_threshold),
    }
}
