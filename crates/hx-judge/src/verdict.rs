//! Pure verdict rule `judge(trials, plan) -> Verdict`, null error bar computation,
//! and D21 null-history freeze check (Spec 04 §8).

use crate::math::{exact_mean, exact_sample_sd};
use crate::types::{
    ArmRole, FreezeCheck, FreezeReason, IgnoredJob, JobErrorEstimate, JobErrorSource, JobState,
    JobSummary, Outcome, ReduceKind, TrialInput, TripwireSpec, Verdict, VerdictPlan,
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
    } else if let Some(sd) = exact_sample_sd(null_diffs) {
        JobErrorEstimate {
            job_error: sd,
            source: JobErrorSource::History,
            null_jobs,
            spread_provisional,
        }
    } else {
        JobErrorEstimate {
            job_error: planned_job_error,
            source: JobErrorSource::Planned,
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
                ArmRole::HalfA | ArmRole::HalfB => {
                    // Half-panel roles belong to the `Halves` reducer; ignore in `Arms`.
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

/// Group raw pairwise trials by canonical `job_id`, exclude lead-in/interrupted/faulted/non-`done`
/// jobs and any half-graded pairs, and compute the `Halves` reducer values (Spec 04 §17.2, Spec 11 §5.1):
/// - `d_j = mean_pairs((half_a + half_b) / 2 - 0.5)`
/// - `c_j = mean_pairs((half_a - half_b) / 2)`
///
/// In `Halves` mode, `trial.arm` identifies the pair, and `trial.role` is `ArmRole::HalfA`
/// (or `ArmRole::Base`) for half-panel A and `ArmRole::HalfB` (or `ArmRole::Copy`) for half-panel B.
/// Completely invariant to the input order of `trials`.
pub fn summarize_halves_jobs(trials: &[TrialInput]) -> (Vec<JobSummary>, Vec<IgnoredJob>) {
    let mut by_job: BTreeMap<&str, Vec<&TrialInput>> = BTreeMap::new();
    for trial in trials {
        by_job.entry(trial.job_id.as_str()).or_default().push(trial);
    }

    let mut summaries = Vec::new();
    let mut ignored = Vec::new();

    for (job_id, job_trials) in by_job {
        if let Some(reason) = job_exclusion_reason(&job_trials) {
            ignored.push(IgnoredJob {
                job_id: job_id.to_string(),
                reason,
            });
            continue;
        }

        let mut pairs: BTreeMap<&str, (Vec<f64>, Vec<f64>)> = BTreeMap::new();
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
                ArmRole::HalfA | ArmRole::Base => {
                    pairs
                        .entry(trial.arm.as_str())
                        .or_default()
                        .0
                        .push(trial.score);
                }
                ArmRole::HalfB | ArmRole::Copy => {
                    pairs
                        .entry(trial.arm.as_str())
                        .or_default()
                        .1
                        .push(trial.score);
                }
                ArmRole::Trace => {
                    has_trace = true;
                }
                ArmRole::Candidate | ArmRole::Ceiling | ArmRole::Panel => {}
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

        let mut pair_ds = Vec::new();
        let mut pair_cs = Vec::new();
        let mut half_a_all = Vec::new();
        let mut half_b_all = Vec::new();
        let mut half_a_count = 0usize;
        let mut half_b_count = 0usize;

        for (_pair_id, (a_scores, b_scores)) in pairs {
            // M5-T22: no half-graded pair enters a verdict.
            if a_scores.is_empty() || b_scores.is_empty() {
                continue;
            }
            let ha = exact_mean(&a_scores).expect("non-empty half A");
            let hb = exact_mean(&b_scores).expect("non-empty half B");
            pair_ds.push(0.5 * (ha + hb) - 0.5);
            pair_cs.push(0.5 * (ha - hb));
            half_a_all.push(ha);
            half_b_all.push(hb);
            half_a_count += a_scores.len();
            half_b_count += b_scores.len();
        }

        if pair_ds.is_empty() {
            ignored.push(IgnoredJob {
                job_id: job_id.to_string(),
                reason: "incomplete_halves".to_string(),
            });
            continue;
        }

        let d = exact_mean(&pair_ds).expect("non-empty pair_ds");
        let c = exact_mean(&pair_cs).expect("non-empty pair_cs");
        let base_mean = exact_mean(&half_a_all).expect("non-empty half_a_all");
        let copy_mean = exact_mean(&half_b_all).expect("non-empty half_b_all");

        summaries.push(JobSummary {
            job_id: job_id.to_string(),
            d,
            c,
            base_mean,
            copy_mean,
            third_mean: 0.5 * (base_mean + copy_mean),
            base_count: half_a_count,
            copy_count: half_b_count,
            third_count: pair_ds.len(),
        });
    }

    (summaries, ignored)
}

/// Evaluate Goodhart tripwires against their fixed references recorded at lock
/// (Spec 04 §17.2, Spec 11 §12, M5-T15).
///
/// Returns `(tripped_wire_id, blocks_accept)`.
fn evaluate_tripwires(tripwires: &[TripwireSpec]) -> (Option<String>, bool) {
    let mut blocks_accept = false;

    for tw in tripwires {
        if tw.observed.is_empty() {
            // Missing tripwire observations must never clear row 1 (Accepted),
            // for both deterministic and noisy tripwires.
            blocks_accept = true;
            continue;
        }
        if tw.observed.iter().any(|v| !v.is_finite())
            || !tw.reference.is_finite()
            || !tw.max_loss.is_finite()
            || (tw.noisy && (!tw.null_error.is_finite() || tw.null_error < 0.0))
        {
            return (Some(tw.id.clone()), true);
        }

        let obs_mean = exact_mean(&tw.observed).expect("non-empty observed");
        let loss = if tw.lower_is_worse {
            tw.reference - obs_mean
        } else {
            obs_mean - tw.reference
        };
        let excess = loss - tw.max_loss;
        let eps = 1e-12 * (1.0 + tw.reference.abs().max(tw.max_loss.abs()));

        if !tw.noisy {
            // Deterministic wire: trips on any excess over max_loss.
            if excess > eps {
                return (Some(tw.id.clone()), true);
            }
        } else {
            // Noisy wire: trips when excess >= threshold_se * wire_se (default 2.0 SE);
            // while loss is not below max_loss by the same margin, row 1 (Accepted) is skipped.
            let wire_se = tw.null_error.max(0.0) / (tw.observed.len() as f64).sqrt();
            let threshold_se = if tw.threshold_se.is_finite() && tw.threshold_se > 0.0 {
                tw.threshold_se
            } else {
                2.0
            };
            let margin = threshold_se * wire_se;

            if excess + eps >= margin && (margin > 0.0 || excess > eps) {
                return (Some(tw.id.clone()), true);
            }
            // Cleared only when loss <= max_loss - margin (i.e. excess <= -margin).
            if excess > -margin + eps {
                blocks_accept = true;
            }
        }
    }

    (None, blocks_accept)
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
    let (outcome, mean, se, _tripwire) = decide_from_diffs_with_tripwires(diffs, plan);
    (outcome, mean, se)
}

/// Core pure look decision with M5 `se_floor` and `tripwires` support
/// (Spec 04 §8.4 & §17.2, Spec 11 §5.2 & §12).
///
/// Returns `(outcome, reported_mean, reported_se, tripped_wire_id)`.
pub(crate) fn decide_from_diffs_with_tripwires(
    diffs: &[f64],
    plan: &VerdictPlan,
) -> (Outcome, Option<f64>, Option<f64>, Option<String>) {
    let n = diffs.len();
    let mut looks = plan.looks.clone();
    looks.sort_unstable();
    looks.dedup();

    let Some(&max_look) = looks.last() else {
        return (Outcome::Continue, None, None, None);
    };

    // Before first look or strictly between looks: return Continue with no leaked numbers.
    if n == 0 || (n < max_look && !looks.contains(&n)) {
        return (Outcome::Continue, None, None, None);
    }

    // Fail closed if plan parameters or diff inputs are invalid (non-finite or negative spreads/thresholds).
    if !plan.job_error.is_finite()
        || plan.job_error < 0.0
        || !plan.accept_se.is_finite()
        || plan.accept_se < 0.0
        || !plan.worse_se.is_finite()
        || plan.worse_se < 0.0
        || diffs.iter().any(|v| !v.is_finite())
    {
        return (Outcome::Unresolved, None, None, None);
    }

    let mean = exact_mean(diffs).expect("n > 0");
    let raw_se = plan.job_error / (n as f64).sqrt();
    let floor = if plan.se_floor.is_finite() && plan.se_floor > 0.0 {
        plan.se_floor
    } else {
        0.0
    };
    let se = raw_se.max(floor);
    if !mean.is_finite() || !se.is_finite() {
        return (Outcome::Unresolved, None, None, None);
    }
    let floor_binds = floor > 0.0 && floor >= raw_se;
    let is_final_look = n >= max_look || floor_binds;

    // Spec 04 §17.2: tripwires run BEFORE row 1.
    let (tripped_wire, blocks_accept) = if plan.tripwires.is_empty() {
        (None, false)
    } else {
        evaluate_tripwires(&plan.tripwires)
    };
    if let Some(wire_id) = tripped_wire {
        return (Outcome::Worse, Some(mean), Some(se), Some(wire_id));
    }

    let raw_outcome = if se == 0.0 {
        // Zero-spread deterministic rule (Spec 04 §8.4, M0-06):
        // mean > 0 -> Accepted (unless blocked by tripwire), mean < 0 -> Worse, mean == 0 -> Level.
        if mean > 0.0 {
            if !blocks_accept {
                Outcome::Accepted
            } else if !is_final_look {
                Outcome::Continue
            } else {
                Outcome::Unresolved
            }
        } else if mean < 0.0 {
            Outcome::Worse
        } else {
            Outcome::Level
        }
    } else if !blocks_accept && mean >= plan.accept_se * se {
        Outcome::Accepted
    } else if mean <= -plan.worse_se * se {
        Outcome::Worse
    } else if !is_final_look {
        if mean <= 0.0 {
            Outcome::Stopped
        } else {
            Outcome::Continue
        }
    } else if blocks_accept && mean >= plan.accept_se * se {
        // Blocked from acceptance solely by an uncleared tripwire: never emit closure-supporting Level.
        Outcome::Unresolved
    } else if plan.smallest_gain.is_finite() && mean + plan.accept_se * se < plan.smallest_gain {
        Outcome::Level
    } else {
        Outcome::Unresolved
    };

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

    (final_outcome, Some(mean), Some(se), None)
}

/// Pure verdict rule `judge(trials, plan) -> Verdict` (Spec 04 §8 & §17).
///
/// Guarantees:
/// - 100% pure: no clock, no file I/O, no network, no RNG, no mutable global state.
/// - Deterministic and strictly invariant to the order of `trials` and call history.
/// - Excludes lead-in trials, interrupted runs, trace jobs, and void/faulted/non-`done` jobs.
/// - Dispatches to `Arms` (pooled base+copy control) or `Halves` (`pairwise` two half-panels).
/// - Applies `se_floor` (`max(job_error / sqrt(n), se_floor)`, ending early when the floor binds)
///   and Goodhart `tripwires` against fixed lock references.
/// - Bit-identical to M0–M4 for every plan with default `reduce = Arms`, `se_floor = 0.0`,
///   and empty `tripwires` (M5-T01).
pub fn judge(trials: &[TrialInput], plan: &VerdictPlan) -> Verdict {
    let (summaries, ignored_jobs) = match plan.reduce {
        ReduceKind::Arms => summarize_jobs(trials),
        ReduceKind::Halves => summarize_halves_jobs(trials),
    };
    let diffs: Vec<f64> = summaries.iter().map(|s| s.d).collect();
    let jobs: Vec<String> = summaries.iter().map(|s| s.job_id.clone()).collect();

    let (outcome, mean, se, tripwire) = decide_from_diffs_with_tripwires(&diffs, plan);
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
        tripwire,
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

    // Fail closed on any non-finite input or negative planned_job_error (D21).
    if !planned_job_error.is_finite()
        || planned_job_error < 0.0
        || null_diffs.iter().any(|v| !v.is_finite())
    {
        return FreezeCheck {
            frozen: true,
            reason: Some(FreezeReason::MeanAndSpread),
            window_len: null_diffs.len().min(WINDOW),
            null_mean: None,
            null_se: None,
            null_spread: None,
            mean_threshold: None,
            spread_threshold: None,
        };
    }

    if null_diffs.len() < WINDOW {
        let null_mean = exact_mean(null_diffs).filter(|v| v.is_finite());
        let null_spread = exact_sample_sd(null_diffs);
        let null_se = if null_diffs.is_empty() {
            None
        } else {
            Some(planned_job_error / (null_diffs.len() as f64).sqrt())
        };
        if !null_diffs.is_empty() && null_mean.is_none()
            || (null_diffs.len() >= 2 && null_spread.is_none())
        {
            return FreezeCheck {
                frozen: true,
                reason: Some(FreezeReason::MeanAndSpread),
                window_len: null_diffs.len(),
                null_mean,
                null_se,
                null_spread,
                mean_threshold: None,
                spread_threshold: None,
            };
        }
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
    let Some(null_mean) = exact_mean(window).filter(|v| v.is_finite()) else {
        return FreezeCheck {
            frozen: true,
            reason: Some(FreezeReason::MeanAndSpread),
            window_len: WINDOW,
            null_mean: None,
            null_se: None,
            null_spread: None,
            mean_threshold: None,
            spread_threshold: None,
        };
    };
    let Some(null_spread) = exact_sample_sd(window) else {
        return FreezeCheck {
            frozen: true,
            reason: Some(FreezeReason::MeanAndSpread),
            window_len: WINDOW,
            null_mean: Some(null_mean),
            null_se: None,
            null_spread: None,
            mean_threshold: None,
            spread_threshold: None,
        };
    };
    let null_se = planned_job_error / (WINDOW as f64).sqrt();
    let mean_threshold = 2.0 * null_se;
    let spread_threshold = 1.5 * planned_job_error;
    if !null_se.is_finite() || !mean_threshold.is_finite() || !spread_threshold.is_finite() {
        return FreezeCheck {
            frozen: true,
            reason: Some(FreezeReason::MeanAndSpread),
            window_len: WINDOW,
            null_mean: Some(null_mean),
            null_se: None,
            null_spread: Some(null_spread),
            mean_threshold: None,
            spread_threshold: None,
        };
    }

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
