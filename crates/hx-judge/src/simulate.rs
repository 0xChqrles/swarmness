//! Planning table simulation (Spec 04 §8.8, M0-06, M0-T03),
//! M0-T01 null resampling bootstrap, and M0-T10 byte-identical pair backtest.

use crate::math::{exact_mean, exact_sample_sd, SplitMix64};
use crate::types::{
    ArmRole, JobErrorSource, JobState, JudgeError, Outcome, TrialInput, VerdictPlan,
};
use crate::verdict::{compute_job_error, decide_from_diffs, summarize_jobs};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::f64::consts::SQRT_2;

// ---------------------------------------------------------------------------
// Planning Table Simulation (Spec 04 §8.8, M0-06, M0-T03)
// ---------------------------------------------------------------------------

/// Configuration for [`simulate_planning_table`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimulationConfig {
    /// True gains to simulate, e.g. `[0.0, 0.3, 0.6, 1.2]`.
    pub true_gains: Vec<f64>,
    /// `job_error` used by the judge's plan.
    pub plan_job_error: f64,
    /// True per-job `sd(copy - base)` of the simulated instrument.
    pub true_job_error: f64,
    /// Scheduled look counts (default `[2, 4, 8]`).
    pub looks: Vec<usize>,
    /// Accept threshold in standard errors (default `2.0`).
    pub accept_se: f64,
    /// Worse threshold in standard errors (default `2.0`).
    pub worse_se: f64,
    /// Pack's smallest useful gain (default `0.3`).
    pub smallest_gain: f64,
    /// Number of simulated candidates per true gain.
    pub candidates_per_gain: usize,
    /// Deterministic PRNG seed (always printed with results).
    pub seed: u64,
    /// When `true` (M0-T03), simulates 3 independent arms (`base`, `copy`, `candidate`)
    /// with pooled control `d_j = cand - (base + copy) / 2` where each arm has SD
    /// `true_job_error / sqrt(2)`.
    /// When `false` (Spec 04 §8.8 planning table), draws `d_j ~ Normal(gain, true_job_error^2)`
    /// directly.
    pub pool_control: bool,
}

impl SimulationConfig {
    /// Default configuration matching M0-T03 (pooled control) or Spec 04 §8.8 (direct draw).
    pub fn default_for_error(job_error: f64, pool_control: bool, seed: u64) -> Self {
        Self {
            true_gains: vec![0.0, 0.3, 0.6, 1.2],
            plan_job_error: job_error,
            true_job_error: job_error,
            looks: vec![2, 4, 8],
            accept_se: 2.0,
            worse_se: 2.0,
            smallest_gain: 0.3,
            candidates_per_gain: 10_000,
            seed,
            pool_control,
        }
    }
}

/// One row of a simulated planning table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimulationRow {
    pub true_gain: f64,
    pub candidates: usize,
    pub accepted: usize,
    pub worse: usize,
    pub stopped: usize,
    pub level: usize,
    pub unresolved: usize,
    pub accepted_share: f64,
    pub stopped_share: f64,
    pub mean_jobs: f64,
}

/// Complete output of [`simulate_planning_table`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanningTable {
    pub config: SimulationConfig,
    pub rows: Vec<SimulationRow>,
}

/// Run a deterministic seeded simulation of the verdict rule across `config.true_gains`.
pub fn simulate_planning_table(config: &SimulationConfig) -> PlanningTable {
    let mut looks = config.looks.clone();
    looks.sort_unstable();
    looks.dedup();
    let max_look = looks.last().copied().unwrap_or(8);

    let plan = VerdictPlan {
        looks: looks.clone(),
        accept_se: config.accept_se,
        worse_se: config.worse_se,
        job_error: config.plan_job_error,
        job_error_source: JobErrorSource::History,
        null_jobs: 20,
        spread_provisional: false,
        smallest_gain: config.smallest_gain,
        blind_spot: None,
        ..VerdictPlan::default_planned()
    };

    let mut rng = SplitMix64::new(config.seed);
    let arm_sd = config.true_job_error / SQRT_2;
    let mut rows = Vec::with_capacity(config.true_gains.len());

    for &true_gain in &config.true_gains {
        let mut accepted = 0usize;
        let mut worse = 0usize;
        let mut stopped = 0usize;
        let mut level = 0usize;
        let mut unresolved = 0usize;
        let mut total_jobs = 0u64;
        let mut diffs = Vec::with_capacity(max_look);

        for _ in 0..config.candidates_per_gain {
            diffs.clear();
            let mut outcome = Outcome::Unresolved;
            let mut jobs_used = max_look;

            for &look in &looks {
                while diffs.len() < look {
                    let d = if config.pool_control {
                        let base = arm_sd * rng.next_normal();
                        let copy = arm_sd * rng.next_normal();
                        let cand = true_gain + arm_sd * rng.next_normal();
                        cand - 0.5 * (base + copy)
                    } else {
                        true_gain + config.true_job_error * rng.next_normal()
                    };
                    diffs.push(d);
                }

                let (o, _, _) = decide_from_diffs(&diffs, &plan);
                if o.is_terminal() {
                    outcome = o;
                    jobs_used = look;
                    break;
                }
            }

            total_jobs += jobs_used as u64;
            match outcome {
                Outcome::Accepted => accepted += 1,
                Outcome::Worse => worse += 1,
                Outcome::Stopped => stopped += 1,
                Outcome::Level => level += 1,
                Outcome::Unresolved | Outcome::Continue | Outcome::Rider => unresolved += 1,
            }
        }

        let n = config.candidates_per_gain.max(1) as f64;
        rows.push(SimulationRow {
            true_gain,
            candidates: config.candidates_per_gain,
            accepted,
            worse,
            stopped,
            level,
            unresolved,
            accepted_share: (accepted as f64) / n,
            stopped_share: (stopped as f64) / n,
            mean_jobs: (total_jobs as f64) / n,
        });
    }

    PlanningTable {
        config: config.clone(),
        rows,
    }
}

/// Format a [`PlanningTable`] as a human-readable table showing seed, noise settings,
/// accepted share, stopped share, and mean jobs per true gain.
pub fn format_planning_table(table: &PlanningTable) -> String {
    let mode = if table.config.pool_control {
        "pooled-control"
    } else {
        "direct-draw"
    };
    let mut out = String::new();
    out.push_str(&format!(
        "Planning table ({mode}, seed={}, n={}/gain, plan_job_error={:.3}, true_job_error={:.3}, looks={:?})\n",
        table.config.seed,
        table.config.candidates_per_gain,
        table.config.plan_job_error,
        table.config.true_job_error,
        table.config.looks,
    ));
    out.push_str("true_gain | accepted | stopped | mean_jobs\n");
    out.push_str("----------|----------|---------|----------\n");
    for row in &table.rows {
        out.push_str(&format!(
            "{:>9.2} | {:>7.1}% | {:>6.1}% | {:>9.2}\n",
            row.true_gain,
            row.accepted_share * 100.0,
            row.stopped_share * 100.0,
            row.mean_jobs,
        ));
    }
    out
}

// ---------------------------------------------------------------------------
// M0-T01 Null Resampling Bootstrap
// ---------------------------------------------------------------------------

/// Configuration for [`resample_null_test`] and [`resample_null_diffs`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NullResampleConfig {
    pub seed: u64,
    /// Number of resampled worthless candidates (M0-T01 default: 1,000).
    pub candidates: usize,
    /// Maximum accepted share for M0-T01 pass (default `0.07`, i.e. 70/1000).
    pub max_accepted_share: f64,
    pub looks: Vec<usize>,
    pub accept_se: f64,
    pub worse_se: f64,
    pub smallest_gain: f64,
    pub planned_per_job_spread: f64,
    pub planned_per_round_spread: f64,
}

impl Default for NullResampleConfig {
    fn default() -> Self {
        Self {
            seed: 0,
            candidates: 1_000,
            max_accepted_share: 0.07,
            looks: vec![2, 4, 8],
            accept_se: 2.0,
            worse_se: 2.0,
            smallest_gain: 0.3,
            planned_per_job_spread: 0.25,
            planned_per_round_spread: 0.43,
        }
    }
}

/// Output of M0-T01 null resampling test.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NullResampleReport {
    pub seed: u64,
    pub null_jobs: usize,
    pub candidates: usize,
    pub spread_provisional: bool,
    pub job_error_used: f64,
    pub job_error_source: JobErrorSource,
    pub per_round_spread: Option<f64>,
    pub planned_per_round_spread: f64,
    pub per_job_spread: f64,
    pub planned_per_job_spread: f64,
    pub expected_per_job_spread: Option<f64>,
    pub hidden_job_error: Option<f64>,
    pub mean_null_diff: f64,
    pub mean_null_se: f64,
    pub centred_accepted: usize,
    pub centred_accepted_share: f64,
    pub raw_accepted: usize,
    pub raw_accepted_share: f64,
    pub passed: bool,
}

/// Run M0-T01 null resampling from full null-job trials (computes both per-round and
/// per-job spreads, hidden job error, centred and raw bootstrap over worthless candidates).
pub fn resample_null_test(
    trials: &[TrialInput],
    config: &NullResampleConfig,
) -> Result<NullResampleReport, JudgeError> {
    let (summaries, _) = summarize_jobs(trials);
    if summaries.len() < 2 {
        return Err(JudgeError::InsufficientNullJobs {
            found: summaries.len(),
            required: 2,
        });
    }

    // Collect within-round copy-minus-base differences for every valid job.
    let valid_ids: BTreeMap<&str, usize> = summaries
        .iter()
        .enumerate()
        .map(|(idx, s)| (s.job_id.as_str(), idx))
        .collect();

    let mut per_job_base: BTreeMap<&str, Vec<(u32, f64)>> = BTreeMap::new();
    let mut per_job_copy: BTreeMap<&str, Vec<(u32, f64)>> = BTreeMap::new();
    for t in trials {
        if t.lead_in || t.interrupted || !valid_ids.contains_key(t.job_id.as_str()) {
            continue;
        }
        match t.role {
            ArmRole::Base => per_job_base
                .entry(t.job_id.as_str())
                .or_default()
                .push((t.index, t.score)),
            ArmRole::Copy => per_job_copy
                .entry(t.job_id.as_str())
                .or_default()
                .push((t.index, t.score)),
            _ => {}
        }
    }

    let mut round_diffs = Vec::new();
    let mut rounds_counts = Vec::new();
    for s in &summaries {
        if let (Some(mut b), Some(mut c)) = (
            per_job_base.remove(s.job_id.as_str()),
            per_job_copy.remove(s.job_id.as_str()),
        ) {
            b.sort_by_key(|&(idx, _)| idx);
            c.sort_by_key(|&(idx, _)| idx);
            let r = b.len().min(c.len());
            if r > 0 {
                rounds_counts.push(r as f64);
                for i in 0..r {
                    round_diffs.push(c[i].1 - b[i].1);
                }
            }
        }
    }

    let per_round_spread = exact_sample_sd(&round_diffs);
    let mean_rounds = exact_mean(&rounds_counts);
    let null_diffs: Vec<f64> = summaries.iter().map(|s| s.c).collect();

    let mut report = resample_null_diffs(&null_diffs, config)?;
    report.per_round_spread = per_round_spread;
    if let (Some(round_sd), Some(r)) = (per_round_spread, mean_rounds) {
        if r > 0.0 {
            let expected = round_sd / r.sqrt();
            let hidden = (report.per_job_spread * report.per_job_spread - expected * expected)
                .max(0.0)
                .sqrt();
            report.expected_per_job_spread = Some(expected);
            report.hidden_job_error = Some(hidden);
        }
    }
    Ok(report)
}

/// Run M0-T01 centred + raw bootstrap resampling directly from per-job `copy - base` values.
pub fn resample_null_diffs(
    null_diffs: &[f64],
    config: &NullResampleConfig,
) -> Result<NullResampleReport, JudgeError> {
    if null_diffs.len() < 2 {
        return Err(JudgeError::InsufficientNullJobs {
            found: null_diffs.len(),
            required: 2,
        });
    }
    if null_diffs.iter().any(|v| !v.is_finite()) {
        return Err(JudgeError::InvalidPlan {
            detail: "null_diffs must contain only finite values".to_string(),
        });
    }
    if !config.planned_per_job_spread.is_finite() || config.planned_per_job_spread < 0.0 {
        return Err(JudgeError::InvalidPlan {
            detail: "planned_per_job_spread must be finite and >= 0".to_string(),
        });
    }
    let mut looks = config.looks.clone();
    looks.sort_unstable();
    looks.dedup();
    if looks.is_empty() {
        return Err(JudgeError::InvalidPlan {
            detail: "looks must not be empty".to_string(),
        });
    }

    let null_jobs = null_diffs.len();
    let Some(mean_null_diff) = exact_mean(null_diffs).filter(|v| v.is_finite()) else {
        return Err(JudgeError::InvalidPlan {
            detail: "null_diffs mean is non-finite".to_string(),
        });
    };
    let Some(per_job_spread) = exact_sample_sd(null_diffs) else {
        return Err(JudgeError::InvalidPlan {
            detail: "null_diffs sample SD is non-finite".to_string(),
        });
    };
    let mean_null_se = per_job_spread / (null_jobs as f64).sqrt();

    let est = compute_job_error(null_diffs, config.planned_per_job_spread);
    let plan = VerdictPlan {
        looks: looks.clone(),
        accept_se: config.accept_se,
        worse_se: config.worse_se,
        job_error: est.job_error,
        job_error_source: est.source,
        null_jobs: est.null_jobs,
        spread_provisional: est.spread_provisional,
        smallest_gain: config.smallest_gain,
        blind_spot: None,
        ..VerdictPlan::default_planned()
    };

    let centred: Vec<f64> = null_diffs.iter().map(|&v| v - mean_null_diff).collect();

    let centred_accepted = run_bootstrap(&centred, &plan, config.candidates, config.seed);
    let raw_accepted = run_bootstrap(null_diffs, &plan, config.candidates, config.seed);

    let denom = config.candidates.max(1) as f64;
    let centred_accepted_share = (centred_accepted as f64) / denom;
    let raw_accepted_share = (raw_accepted as f64) / denom;

    // M0-T01 requires at least 10 null jobs and at most 70/1000 (7%) centred accepted.
    let max_accepted = (config.max_accepted_share * denom).floor() as usize;
    let passed = null_jobs >= 10 && centred_accepted <= max_accepted;

    Ok(NullResampleReport {
        seed: config.seed,
        null_jobs,
        candidates: config.candidates,
        spread_provisional: est.spread_provisional,
        job_error_used: est.job_error,
        job_error_source: est.source,
        per_round_spread: None,
        planned_per_round_spread: config.planned_per_round_spread,
        per_job_spread,
        planned_per_job_spread: config.planned_per_job_spread,
        expected_per_job_spread: None,
        hidden_job_error: None,
        mean_null_diff,
        mean_null_se,
        centred_accepted,
        centred_accepted_share,
        raw_accepted,
        raw_accepted_share,
        passed,
    })
}

fn run_bootstrap(pool: &[f64], plan: &VerdictPlan, candidates: usize, seed: u64) -> usize {
    let mut rng = SplitMix64::new(seed);
    let max_look = plan.looks.last().copied().unwrap_or(8);
    let mut accepted = 0usize;
    let mut sample = Vec::with_capacity(max_look);

    for _ in 0..candidates {
        sample.clear();
        for &look in &plan.looks {
            while sample.len() < look {
                let idx = rng.next_usize(pool.len());
                sample.push(pool[idx]);
            }
            let (outcome, _, _) = decide_from_diffs(&sample, plan);
            if outcome.is_terminal() {
                if outcome == Outcome::Accepted {
                    accepted += 1;
                }
                break;
            }
        }
    }

    accepted
}

/// Format an M0-T01 [`NullResampleReport`] including seed, spreads, hidden error,
/// provisional marker, and centred/raw accepted counts.
pub fn format_null_resample_report(report: &NullResampleReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "M0-T01 Null Resample (seed={}, null_jobs={}, candidates={}, status={})\n",
        report.seed,
        report.null_jobs,
        report.candidates,
        if report.passed { "PASS" } else { "FAIL" },
    ));
    if let Some(round_sd) = report.per_round_spread {
        out.push_str(&format!(
            "  per-round spread: {:.4} (planned {:.2})\n",
            round_sd, report.planned_per_round_spread
        ));
    }
    out.push_str(&format!(
        "  per-job spread:   {:.4} (planned {:.2})\n",
        report.per_job_spread, report.planned_per_job_spread
    ));
    if let (Some(expected), Some(hidden)) =
        (report.expected_per_job_spread, report.hidden_job_error)
    {
        out.push_str(&format!(
            "  expected per-job: {:.4}, hidden per-job error: {:.4}\n",
            expected, hidden
        ));
    }
    out.push_str(&format!(
        "  null mean: {:+.4} (se {:.4})\n",
        report.mean_null_diff, report.mean_null_se
    ));
    out.push_str(&format!(
        "  centred accepted: {}/{} ({:.2}%)\n",
        report.centred_accepted,
        report.candidates,
        report.centred_accepted_share * 100.0
    ));
    out.push_str(&format!(
        "  raw accepted:     {}/{} ({:.2}%)\n",
        report.raw_accepted,
        report.candidates,
        report.raw_accepted_share * 100.0
    ));
    if report.spread_provisional {
        out.push_str("  spread provisional\n");
    }
    out
}

// ---------------------------------------------------------------------------
// M0-T10 Identical-Pair Backtest
// ---------------------------------------------------------------------------

/// Outcome of one grouped series in [`backtest_identical_pairs`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacktestSeriesOutcome {
    pub artifact_hash: String,
    pub jobs: Vec<String>,
    pub outcome: Outcome,
    pub mean: Option<f64>,
    pub se: Option<f64>,
}

/// Complete report for M0-T10 byte-identical pair backtest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacktestReport {
    /// Total byte-identical pairs discovered across all valid jobs by non-null artifact hash.
    pub pairs_total: usize,
    /// Pairs consumed in completed judge series.
    pub used_pairs: usize,
    /// Pairs left out because fewer jobs remained than needed to complete a look.
    pub unused_pairs: usize,
    /// Number of completed grouped series evaluated through the judge.
    pub series_total: usize,
    /// Count of completed series with outcome `accepted`.
    pub accepted: usize,
    /// `accepted / series_total` (or `0.0` when `series_total == 0`).
    pub accepted_share: f64,
    /// True when `series_total > 0 && accepted_share <= 0.05`.
    pub passed: bool,
    pub series: Vec<BacktestSeriesOutcome>,
}

#[derive(Debug, Clone)]
struct MatchedPair {
    artifact_hash: String,
    at: String,
    job_id: String,
    diff: f64,
}

struct ArmBucket<'a> {
    artifact: Option<&'a str>,
    consistent: bool,
    role: ArmRole,
    scores: Vec<f64>,
}

struct HashedArm<'a> {
    name: &'a str,
    role: ArmRole,
    scores: Vec<f64>,
}

/// Replay byte-identical arm pairs from stored trials through the judge (M0-T10).
///
/// Rules enforced:
/// - Matches arms strictly by **non-null, non-empty `artifact` hash** (equal arm names or notes
///   are never matched).
/// - Excludes lead-in trials, interrupted trials, faulted jobs, and non-`done` jobs.
/// - Groups matched pairs of the same `artifact` hash in chronological order (`at`, tie-broken
///   by `job_id`) into `plan.looks` (default `[2, 4, 8]`) and counts each completed series once.
/// - Tracks `pairs_total`, `unused_pairs`, `accepted`, and `accepted_share`.
pub fn backtest_identical_pairs(trials: &[TrialInput], plan: &VerdictPlan) -> BacktestReport {
    let mut by_job: BTreeMap<&str, Vec<&TrialInput>> = BTreeMap::new();
    for t in trials {
        by_job.entry(t.job_id.as_str()).or_default().push(t);
    }

    let mut pairs: Vec<MatchedPair> = Vec::new();

    for (job_id, job_trials) in by_job {
        // Exclude jobs with faults, interrupted trials, or non-done state.
        if job_trials.iter().any(|t| {
            t.interrupted
                || t.job_state != JobState::Done
                || t.job_fault.as_deref().is_some_and(|f| !f.is_empty())
        }) {
            continue;
        }

        // Canonical timestamp for this job (earliest non-empty `at`, else empty string).
        let at = job_trials
            .iter()
            .filter_map(|t| t.at.as_deref())
            .filter(|s| !s.is_empty())
            .min()
            .unwrap_or("")
            .to_string();

        // Group counted trials by neutral arm name, recording artifact hashes and roles.
        // Align job-level exclusions with `summarize_jobs`: any non-lead-in trial with a
        // non-finite score or `ArmRole::Trace` excludes the entire job.
        let mut by_arm: BTreeMap<&str, ArmBucket<'_>> = BTreeMap::new();
        let mut has_non_finite = false;
        let mut has_trace = false;
        for t in &job_trials {
            if t.lead_in {
                continue;
            }
            if !t.score.is_finite() {
                has_non_finite = true;
                break;
            }
            if t.role == ArmRole::Trace {
                has_trace = true;
                continue;
            }
            let art = t.artifact.as_deref().filter(|s| !s.is_empty());
            let entry = by_arm.entry(t.arm.as_str()).or_insert_with(|| ArmBucket {
                artifact: art,
                consistent: true,
                role: t.role,
                scores: Vec::new(),
            });
            if entry.artifact != art {
                entry.consistent = false; // inconsistent hash within same arm
            }
            entry.scores.push(t.score);
        }
        if has_non_finite || has_trace {
            continue;
        }

        // Group consistent, non-null artifact arms by their artifact hash.
        let mut by_hash: BTreeMap<&str, Vec<HashedArm<'_>>> = BTreeMap::new();
        for (arm_name, bucket) in by_arm {
            if !bucket.consistent || bucket.scores.is_empty() {
                continue;
            }
            let Some(hash) = bucket.artifact else {
                continue; // Strict M0-T10 rule: null/missing artifact hash is NEVER matched.
            };
            if bucket.role == ArmRole::Trace {
                continue;
            }
            by_hash.entry(hash).or_default().push(HashedArm {
                name: arm_name,
                role: bucket.role,
                scores: bucket.scores,
            });
        }

        for (hash, mut arms) in by_hash {
            if arms.len() < 2 {
                continue;
            }
            // Deterministic order: Base first, Copy second, then evaluated third arm, tie-break by arm name.
            arms.sort_by_key(|a| {
                let rank = match a.role {
                    ArmRole::Base => 0u8,
                    ArmRole::Copy => 1u8,
                    ArmRole::Candidate => 2u8,
                    ArmRole::Ceiling => 3u8,
                    ArmRole::Panel => 4u8,
                    ArmRole::Trace => 5u8,
                    ArmRole::HalfA => 6u8,
                    ArmRole::HalfB => 7u8,
                };
                (rank, a.name)
            });

            let diff = if arms.len() >= 3 {
                // D20 three-arm identical job: pool first two as control, third as candidate.
                let mut control = Vec::with_capacity(arms[0].scores.len() + arms[1].scores.len());
                control.extend_from_slice(&arms[0].scores);
                control.extend_from_slice(&arms[1].scores);
                let control_mean = exact_mean(&control).expect("non-empty control");
                let third_mean = exact_mean(&arms[2].scores).expect("non-empty third");
                third_mean - control_mean
            } else {
                // Two identical arms in the job: second minus first.
                let first_mean = exact_mean(&arms[0].scores).expect("non-empty first");
                let second_mean = exact_mean(&arms[1].scores).expect("non-empty second");
                second_mean - first_mean
            };

            pairs.push(MatchedPair {
                artifact_hash: hash.to_string(),
                at: at.clone(),
                job_id: job_id.to_string(),
                diff,
            });
        }
    }

    let pairs_total = pairs.len();

    // Group pairs by artifact_hash, sorted chronologically (at, job_id) within each hash.
    let mut grouped: BTreeMap<String, Vec<MatchedPair>> = BTreeMap::new();
    for p in pairs {
        grouped.entry(p.artifact_hash.clone()).or_default().push(p);
    }

    let mut looks = plan.looks.clone();
    looks.sort_unstable();
    looks.dedup();

    let mut normalized_plan = plan.clone();
    normalized_plan.looks = looks.clone();

    let mut series = Vec::new();
    let mut used_pairs = 0usize;
    let mut unused_pairs = 0usize;
    let mut accepted = 0usize;

    for (artifact_hash, mut group) in grouped {
        group.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.job_id.cmp(&b.job_id)));

        if looks.is_empty() {
            unused_pairs += group.len();
            continue;
        }

        let mut cursor = 0usize;
        while cursor < group.len() {
            let remaining = group.len() - cursor;
            if remaining < looks[0] {
                unused_pairs += remaining;
                break;
            }

            let mut decided = None;
            for &look in &looks {
                if remaining < look {
                    break;
                }
                let slice = &group[cursor..cursor + look];
                let diffs: Vec<f64> = slice.iter().map(|p| p.diff).collect();
                let (outcome, mean, se) = decide_from_diffs(&diffs, &normalized_plan);
                if outcome.is_terminal() {
                    let jobs = slice.iter().map(|p| p.job_id.clone()).collect();
                    decided = Some((look, outcome, mean, se, jobs));
                    break;
                }
            }

            if let Some((look, outcome, mean, se, jobs)) = decided {
                if outcome == Outcome::Accepted {
                    accepted += 1;
                }
                used_pairs += look;
                cursor += look;
                series.push(BacktestSeriesOutcome {
                    artifact_hash: artifact_hash.clone(),
                    jobs,
                    outcome,
                    mean,
                    se,
                });
            } else {
                // Group ended while the current series was still `continue` (cannot reach next look).
                unused_pairs += remaining;
                break;
            }
        }
    }

    let series_total = series.len();
    let accepted_share = if series_total == 0 {
        0.0
    } else {
        (accepted as f64) / (series_total as f64)
    };
    let passed = series_total > 0 && accepted_share <= 0.05;

    BacktestReport {
        pairs_total,
        used_pairs,
        unused_pairs,
        series_total,
        accepted,
        accepted_share,
        passed,
        series,
    }
}

/// Format an M0-T10 [`BacktestReport`] showing pair counts, unused pairs, accepted count and share.
pub fn format_backtest_report(report: &BacktestReport) -> String {
    format!(
        "M0-T10 Backtest (status={})\n  pairs_total:    {}\n  used_pairs:     {}\n  unused_pairs:   {}\n  series_total:   {}\n  accepted:       {}\n  accepted_share: {:.2}%\n",
        if report.passed { "PASS" } else { "FAIL" },
        report.pairs_total,
        report.used_pairs,
        report.unused_pairs,
        report.series_total,
        report.accepted,
        report.accepted_share * 100.0,
    )
}
