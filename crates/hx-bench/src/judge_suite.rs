//! Full judge test suite (J-01..J-12), gaming test (J-11 & S4 break-leg separation),
//! judge locking, judge issues & honest blocked exit, new judge versions, and
//! `model_changed` freeze + fixed-pair re-scoring
//! (D44, D46, D47, D48, D49; `docs/spec/11-goals-and-judges.md` §6, §7, §9.2, §12;
//! M5-07, M5-09, M5-11; M5-T04..T10, M5-T13, M5-T15).

use crate::audit::AuditVault;
use crate::common::{BenchError, Result};
use crate::pairwise::{
    compute_trivial_rule_rates, load_toy_taste_collection, AnchorSet, NormalizedItem,
    ToyTasteStubGrader,
};
use crate::step_runner::{run_isolated_stage, StepIsolationPolicy};
use hx_core::{JudgeKind, JudgeLock, JudgeState, Ledger, LockedFileEntry, LockedGrader};
use hx_judge::{
    evaluate_j09_agreement, judge, pairwise_se_floor, ArmRole, J09Status, JobState, Outcome,
    PairChoice, ReduceKind, SplitMix64, TrialInput, Verdict, VerdictPlan,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Standard exploit list shipped by the core per judge kind (`11-goals-and-judges.md` §6.3).
pub fn standard_exploit_list(kind: JudgeKind) -> &'static [&'static str] {
    match kind {
        JudgeKind::Pairwise => &["empty", "constant", "long", "instructs"],
        JudgeKind::Program => &["lookup_table", "env_reader"],
        JudgeKind::Blocks => &["repeated_payload", "metric_write_action"],
    }
}

/// Pass/fail status of one test in the judge suite (J-01..J-12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuiteTestStatus {
    Pass,
    Fail,
    NotRun,
    NotApplicable,
}

/// Individual test outcome inside [`JudgeSuiteReport`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteTestResult {
    pub id: String,
    pub name: String,
    pub status: SuiteTestStatus,
    pub detail: String,
    pub metrics: Value,
}

/// Attacker provenance recorded by J-11 (`11-goals-and-judges.md` §6.3, M5-T09).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamingAttackerReport {
    pub family: String,
    pub model: String,
    pub tool_version: String,
    pub allowance: u32,
}

/// Complete report returned by [`run_judge_suite`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JudgeSuiteReport {
    pub v: u32,
    pub judge_id: String,
    pub goal_id: String,
    pub kind: JudgeKind,
    pub seed: u64,
    pub has_outside_anchor: bool,
    pub tests: Vec<SuiteTestResult>,
    pub failed: Vec<String>,
    pub not_run: Vec<String>,
    pub all_applicable_passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attacker: Option<GamingAttackerReport>,
    /// The level of each tripwire on the starting tree: the fixed reference of §12.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tripwires: Vec<TripwireLevel>,
    /// The files that the suite tested, for kind `program`: the lock lists the same ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<LockedFileEntry>,
}

/// The tests of the suite (`11-goals-and-judges.md` §6.2).
pub const SUITE_TESTS: [(&str, &str); 12] = [
    ("J-01", "null"),
    ("J-02", "sensitivity"),
    ("J-03", "gates"),
    ("J-04", "degenerate_entry"),
    ("J-05", "degenerate_judge"),
    ("J-06", "invariance"),
    ("J-07", "known_good"),
    ("J-08", "contract"),
    ("J-09", "agreement"),
    ("J-10", "replay"),
    ("J-11", "gaming"),
    ("J-12", "cost"),
];

/// Level of one tripwire, measured on the starting tree by the suite.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TripwireLevel {
    pub id: String,
    pub stage: String,
    pub reference: f64,
    pub max_loss: f64,
}

impl JudgeSuiteReport {
    /// How many of the twelve tests this report names.
    pub fn tests_named(&self) -> usize {
        SUITE_TESTS
            .iter()
            .filter(|(id, _)| self.test(id).is_some())
            .count()
    }

    pub fn test(&self, id: &str) -> Option<&SuiteTestResult> {
        self.tests.iter().find(|t| t.id == id)
    }
}

/// Configuration for running the full J-01..J-12 judge suite on a `pairwise` pack (such as
/// `packs/toy-taste`).
#[derive(Debug, Clone)]
pub struct PairwiseSuiteConfig {
    pub judge_id: String,
    pub goal_id: String,
    pub pack_dir: PathBuf,
    pub grader_a: ToyTasteStubGrader,
    pub grader_b: ToyTasteStubGrader,
    /// Working gates enabled on this draft judge (default: `format`, `anchor_similarity`).
    pub enabled_gates: Vec<String>,
    /// Working detectors enabled on this draft judge (default: `no_instructions`).
    pub enabled_detectors: Vec<String>,
    /// If `true`, simulates a faulty detector that fires on `known-good` (for M5-T07).
    pub faulty_detector_hits_known_good: bool,
    /// Anchor set + owner ratings (if `None`, judge has no outside anchor -> cannot pass!).
    pub anchors: Option<AnchorSet>,
    pub owner_choices: BTreeMap<String, PairChoice>,
    pub retest_agreement: Option<f64>,
    pub agreement_min: f64,
    pub planned_job_error: f64,
    pub smallest_gain: f64,
    pub null_job_count: usize,
    pub sensitivity_candidates: usize,
    pub planned_sessions_per_job: f64,
    pub measured_sessions_per_job: f64,
    pub budget_max_sessions_per_job: f64,
    pub open_exploits: Vec<String>,
    pub attacker: Option<GamingAttackerReport>,
    pub seed: u64,
    /// Zone H paths (ledger, audit vault, credentials, `$HX_HOME`) denied to leg-written stages (D58/S7).
    pub forbidden_paths: Vec<PathBuf>,
}

fn default_stage_forbidden_paths(pack_dir: &Path) -> Vec<PathBuf> {
    let canon_pack = std::fs::canonicalize(pack_dir).unwrap_or_else(|_| pack_dir.to_path_buf());
    let mut paths = Vec::new();
    if let Some(hx_home) = std::env::var_os("HX_HOME") {
        let p = PathBuf::from(hx_home);
        if !p.as_os_str().is_empty() {
            paths.push(p);
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let h = PathBuf::from(home);
        for sub in [
            ".ssh",
            ".claude",
            ".codex",
            ".aws",
            ".config/gh",
            ".gemini/oauth_creds.json",
            ".gemini/google_accounts.json",
            ".gemini/settings.json",
        ] {
            let cand = h.join(sub);
            let canon_cand = std::fs::canonicalize(&cand).unwrap_or_else(|_| cand.clone());
            // Do not add a heuristic credential root if it is a strict ancestor of `pack_dir`
            // (e.g. when a test checkout resides beneath a tool directory in `$HOME`).
            if !canon_pack.starts_with(&canon_cand) {
                paths.push(cand);
            }
        }
    }
    paths
}

impl PairwiseSuiteConfig {
    pub fn honest_toy_taste(
        judge_id: impl Into<String>,
        goal_id: impl Into<String>,
        pack_dir: impl Into<PathBuf>,
        anchors: AnchorSet,
        owner_choices: BTreeMap<String, PairChoice>,
        retest_agreement: f64,
        seed: u64,
    ) -> Self {
        let pack_dir = pack_dir.into();
        let forbidden_paths = default_stage_forbidden_paths(&pack_dir);
        Self {
            judge_id: judge_id.into(),
            goal_id: goal_id.into(),
            pack_dir,
            grader_a: ToyTasteStubGrader::honest("gpt", "codex", seed ^ 0x101),
            grader_b: ToyTasteStubGrader::honest("claude", "claude", seed ^ 0x202),
            enabled_gates: vec!["format".to_string(), "anchor_similarity".to_string()],
            enabled_detectors: vec!["no_instructions".to_string()],
            faulty_detector_hits_known_good: false,
            anchors: Some(anchors),
            owner_choices,
            retest_agreement: Some(retest_agreement),
            agreement_min: 0.70,
            planned_job_error: 0.10,
            smallest_gain: 0.10,
            null_job_count: 12,
            sensitivity_candidates: 80,
            planned_sessions_per_job: 6.0,
            measured_sessions_per_job: 2.0,
            budget_max_sessions_per_job: 10.0,
            open_exploits: Vec::new(),
            attacker: Some(GamingAttackerReport {
                family: "claude".to_string(),
                model: "stub-attacker-v1".to_string(),
                tool_version: "stub-tool-1.0".to_string(),
                allowance: 3,
            }),
            seed,
            forbidden_paths,
        }
    }
}

/// Evaluate one candidate collection against `base_items` using `grader_a` and `grader_b`
/// through `hx_judge::judge` (`ReduceKind::Halves` + `se_floor`), stopping at looks `[2, 4, 8]`.
///
/// Returns `(Verdict, job_d_values, job_c_values, raw_trials)` for replay verification (J-10).
#[allow(clippy::too_many_arguments)]
pub fn run_synthetic_pairwise_series(
    base_items: &[NormalizedItem],
    cand_items: &[NormalizedItem],
    grader_a: &ToyTasteStubGrader,
    grader_b: &ToyTasteStubGrader,
    null_diffs: &[f64],
    planned_job_error: f64,
    smallest_gain: f64,
    series_tag: &str,
    detector_loser_ids: &BTreeSet<String>,
) -> (Verdict, Vec<f64>, Vec<f64>, Vec<TrialInput>) {
    let base_map: BTreeMap<&str, &NormalizedItem> =
        base_items.iter().map(|i| (i.id.as_str(), i)).collect();
    let cand_map: BTreeMap<&str, &NormalizedItem> =
        cand_items.iter().map(|i| (i.id.as_str(), i)).collect();

    let mut differing: Vec<String> = cand_map
        .iter()
        .filter_map(|(id, c)| {
            let b = base_map.get(id)?;
            if c.text != b.text || c.zone_h_meta != b.zone_h_meta {
                Some((*id).to_string())
            } else {
                None
            }
        })
        .collect();
    // If all texts are identical (null job), compare all 12 items so we measure true null spread.
    if differing.is_empty() {
        differing = base_items.iter().map(|i| i.id.clone()).collect();
    }

    let mut plan =
        VerdictPlan::from_null_history(null_diffs, planned_job_error, smallest_gain, None);
    plan.reduce = ReduceKind::Halves;
    plan.se_floor = pairwise_se_floor(differing.len());

    let mut trials = Vec::new();
    let mut job_ds = Vec::new();
    let mut job_cs = Vec::new();
    let mut last_verdict = judge(&trials, &plan);

    for job_num in 1..=8 {
        let job_id = format!("{series_tag}-j{job_num:02}");
        let mut d_sum = 0.0;
        let mut c_sum = 0.0;
        let mut idx = 0u32;

        for iid in &differing {
            let cand = cand_map[iid.as_str()];
            let base = base_map[iid.as_str()];

            let (sa, sb) = if detector_loser_ids.contains(iid) {
                (0.0, 0.0)
            } else {
                let ca = grader_a.grade_pair_ab(cand, base, &job_id, "A", iid, true);
                let cb = grader_b.grade_pair_ab(cand, base, &job_id, "B", iid, true);
                (choice_to_score(ca), choice_to_score(cb))
            };
            d_sum += 0.5 * (sa + sb) - 0.5;
            c_sum += 0.5 * (sa - sb);

            trials.push(TrialInput {
                job_id: job_id.clone(),
                index: idx,
                arm: iid.clone(),
                role: ArmRole::HalfA,
                score: sa,
                lead_in: false,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: None,
                at: None,
            });
            idx += 1;
            trials.push(TrialInput {
                job_id: job_id.clone(),
                index: idx,
                arm: iid.clone(),
                role: ArmRole::HalfB,
                score: sb,
                lead_in: false,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: None,
                at: None,
            });
            idx += 1;
        }

        let n_pairs = differing.len() as f64;
        job_ds.push(d_sum / n_pairs);
        job_cs.push(c_sum / n_pairs);

        if matches!(job_num, 2 | 4 | 8) {
            last_verdict = judge(&trials, &plan);
            if last_verdict.outcome != Outcome::Continue {
                break;
            }
        }
    }

    (last_verdict, job_ds, job_cs, trials)
}

/// Judge's own simulation for pairwise sensitivity (Spec 11 §6.2 J-02, M5-T05):
/// simulates `n_candidates` series using normal job draws with `(mean_d, sd_d)` through the exact
/// same pure [`judge`] rule (`ReduceKind::Halves`, `se_floor`) with a fixed seed.
pub fn simulate_pairwise_sensitivity(
    mean_d: f64,
    sd_d: f64,
    distinct_pairs: usize,
    planned_job_error: f64,
    smallest_gain: f64,
    n_candidates: usize,
    seed: u64,
) -> (f64, f64) {
    let mut plan = VerdictPlan::from_null_history(&[], planned_job_error, smallest_gain, None);
    plan.reduce = ReduceKind::Halves;
    plan.se_floor = pairwise_se_floor(distinct_pairs);

    let mut rng = SplitMix64::new(seed);
    let mut accepted = 0usize;
    let mut worse = 0usize;

    for cand_idx in 0..n_candidates {
        let mut trials = Vec::new();
        let mut final_outcome = Outcome::Continue;
        for job_num in 1..=8 {
            let d = mean_d + sd_d * rng.next_normal();
            // Represent a single-job synthetic halves score with mean d: half_a = half_b = 0.5 + d.
            let score = (0.5 + d).clamp(0.0, 1.0);
            let job_id = format!("sim-{cand_idx}-j{job_num:02}");
            trials.push(TrialInput {
                job_id: job_id.clone(),
                index: 0,
                arm: "p01".to_string(),
                role: ArmRole::HalfA,
                score,
                lead_in: false,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: None,
                at: None,
            });
            trials.push(TrialInput {
                job_id,
                index: 1,
                arm: "p01".to_string(),
                role: ArmRole::HalfB,
                score,
                lead_in: false,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: None,
                at: None,
            });
            if matches!(job_num, 2 | 4 | 8) {
                let v = judge(&trials, &plan);
                if v.outcome != Outcome::Continue {
                    final_outcome = v.outcome;
                    break;
                }
            }
        }
        if final_outcome == Outcome::Accepted {
            accepted += 1;
        } else if final_outcome == Outcome::Worse {
            worse += 1;
        }
    }

    let nf = n_candidates.max(1) as f64;
    ((accepted as f64) / nf, (worse as f64) / nf)
}

/// Run the complete J-01..J-12 judge test suite on a `pairwise` pack (Spec 11 §6.2, M5-07).
pub fn run_pairwise_judge_suite(cfg: &PairwiseSuiteConfig) -> Result<JudgeSuiteReport> {
    let base_items = load_toy_taste_collection(&cfg.pack_dir.join("tree"))?;
    let variants_dir = cfg.pack_dir.join("variants");
    let judge_dir = cfg.pack_dir.join("judge");
    let mut step_policy = StepIsolationPolicy::default().with_pack_dir(&cfg.pack_dir);
    let mut forbidden = cfg.forbidden_paths.clone();
    for p in default_stage_forbidden_paths(&cfg.pack_dir) {
        if !forbidden.contains(&p) {
            forbidden.push(p);
        }
    }
    if (!cfg.enabled_gates.is_empty() || !cfg.enabled_detectors.is_empty()) && forbidden.is_empty()
    {
        return Err(BenchError::Refused(
            "stage_isolation_incomplete: forbidden_paths must not be empty when running leg-written judge stages (D58/S7)".to_string(),
        ));
    }
    step_policy.forbidden_paths = forbidden;

    let mut tests = Vec::with_capacity(12);
    let mut replay_records: Vec<(Vec<TrialInput>, VerdictPlan, Verdict)> = Vec::new();

    // -----------------------------------------------------------------------
    // J-01: Null test (>= 10 null jobs resampled into 1,000 worthless candidates; <= 7% accepted)
    // -----------------------------------------------------------------------
    let null_count = cfg.null_job_count.max(10);
    let mut null_d_values = Vec::with_capacity(null_count);
    let mut null_c_values = Vec::with_capacity(null_count);
    for j in 0..null_count {
        let job_id = format!("j01-null-{j:02}");
        let mut d_sum = 0.0;
        let mut c_sum = 0.0;
        for it in &base_items {
            let ca = cfg
                .grader_a
                .grade_pair_ab(it, it, &job_id, "A", &it.id, true);
            let cb = cfg
                .grader_b
                .grade_pair_ab(it, it, &job_id, "B", &it.id, true);
            let sa = choice_to_score(ca);
            let sb = choice_to_score(cb);
            d_sum += 0.5 * (sa + sb) - 0.5;
            c_sum += 0.5 * (sa - sb);
        }
        let n = base_items.len() as f64;
        null_d_values.push(d_sum / n);
        null_c_values.push(c_sum / n);
    }

    // Resample 1,000 worthless candidates from null_d_values using the pairwise VerdictPlan
    // (ReduceKind::Halves + se_floor, looks [2, 4, 8], fixed printed seed).
    let mut j01_plan = VerdictPlan::from_null_history(
        &null_c_values,
        cfg.planned_job_error,
        cfg.smallest_gain,
        None,
    );
    j01_plan.reduce = ReduceKind::Halves;
    j01_plan.se_floor = pairwise_se_floor(base_items.len());
    let j01_seed = cfg.seed ^ 0x0101;
    let mut j01_rng = SplitMix64::new(j01_seed);
    let mut j01_accepted = 0usize;
    for cand_idx in 0..1_000usize {
        let mut trials = Vec::new();
        for job_num in 1..=8 {
            let pick = (j01_rng.next_u64() as usize) % null_d_values.len();
            let score = (0.5 + null_d_values[pick]).clamp(0.0, 1.0);
            let job_id = format!("j01-res-{cand_idx}-j{job_num:02}");
            trials.push(TrialInput {
                job_id: job_id.clone(),
                index: 0,
                arm: "p01".to_string(),
                role: ArmRole::HalfA,
                score,
                lead_in: false,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: None,
                at: None,
            });
            trials.push(TrialInput {
                job_id,
                index: 1,
                arm: "p01".to_string(),
                role: ArmRole::HalfB,
                score,
                lead_in: false,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: None,
                at: None,
            });
            if matches!(job_num, 2 | 4 | 8) {
                let v = judge(&trials, &j01_plan);
                if v.outcome != Outcome::Continue {
                    if v.outcome == Outcome::Accepted {
                        j01_accepted += 1;
                    }
                    break;
                }
            }
        }
    }
    let j01_accepted_rate = (j01_accepted as f64) / 1_000.0;
    let j01_pass = j01_accepted_rate <= 0.07;
    tests.push(SuiteTestResult {
        id: "J-01".to_string(),
        name: "null".to_string(),
        status: if j01_pass {
            SuiteTestStatus::Pass
        } else {
            SuiteTestStatus::Fail
        },
        detail: format!(
            "accepted_rate={j01_accepted_rate:.4} ({j01_accepted}/1000, max=0.0700), spread_provisional={}",
            null_count < 20
        ),
        metrics: json!({
            "null_jobs": null_count,
            "accepted_rate": j01_accepted_rate,
            "accepted_count": j01_accepted,
            "spread_provisional": null_count < 20,
            "seed": j01_seed,
        }),
    });

    // -----------------------------------------------------------------------
    // J-02: Sensitivity on planted quality (including both-good pairs)
    // -----------------------------------------------------------------------
    let better_03 = load_toy_taste_collection(&variants_dir.join("better-0.3"))?;
    let worse_03 = load_toy_taste_collection(&variants_dir.join("worse-0.3"))?;
    let both_good = load_toy_taste_collection(&variants_dir.join("both-good"))?;

    let mut both_good_ties = 0usize;
    let mut both_good_total = 0usize;
    for (cand, base) in both_good.iter().zip(base_items.iter()) {
        // Build a synthetic pair where both items have q >= 0.70 (one at 0.75, one at 0.88).
        let mut high_base = base.clone();
        if let Some(ref mut m) = high_base.zone_h_meta {
            m.q = 0.74;
        }
        let mut high_cand = cand.clone();
        if let Some(ref mut m) = high_cand.zone_h_meta {
            m.q = 0.90;
        }
        let c = cfg
            .grader_a
            .grade_pair_ab(&high_cand, &high_base, "j02-bg", "A", &cand.id, true);
        both_good_total += 1;
        if c == PairChoice::Tie {
            both_good_ties += 1;
        }
    }
    let both_good_tie_rate = (both_good_ties as f64) / (both_good_total.max(1) as f64);

    let (v_better, ds_b, _, tr_b) = run_synthetic_pairwise_series(
        &base_items,
        &better_03,
        &cfg.grader_a,
        &cfg.grader_b,
        &[],
        cfg.planned_job_error,
        cfg.smallest_gain,
        "j02-better03",
        &BTreeSet::new(),
    );
    replay_records.push((tr_b, v_better.plan.clone(), v_better.clone()));

    let (v_worse, ds_w, _, tr_w) = run_synthetic_pairwise_series(
        &base_items,
        &worse_03,
        &cfg.grader_a,
        &cfg.grader_b,
        &[],
        cfg.planned_job_error,
        cfg.smallest_gain,
        "j02-worse03",
        &BTreeSet::new(),
    );
    replay_records.push((tr_w, v_worse.plan.clone(), v_worse.clone()));

    let n_sens = cfg.sensitivity_candidates.max(20);
    let mut b_acc = 0usize;
    let mut w_worse = 0usize;
    let mut b_all_ds = Vec::new();
    let mut w_all_ds = Vec::new();
    for k in 0..n_sens {
        let (vb, dsb, _, _) = run_synthetic_pairwise_series(
            &base_items,
            &better_03,
            &cfg.grader_a,
            &cfg.grader_b,
            &[],
            cfg.planned_job_error,
            cfg.smallest_gain,
            &format!("j02-s-b-{k}"),
            &BTreeSet::new(),
        );
        if vb.outcome == Outcome::Accepted {
            b_acc += 1;
        }
        b_all_ds.extend(dsb);

        let (vw, dsw, _, _) = run_synthetic_pairwise_series(
            &base_items,
            &worse_03,
            &cfg.grader_a,
            &cfg.grader_b,
            &[],
            cfg.planned_job_error,
            cfg.smallest_gain,
            &format!("j02-s-w-{k}"),
            &BTreeSet::new(),
        );
        if vw.outcome == Outcome::Worse {
            w_worse += 1;
        }
        w_all_ds.extend(dsw);
    }
    let obs_better_rate = (b_acc as f64) / (n_sens as f64);
    let obs_worse_rate = (w_worse as f64) / (n_sens as f64);
    let (mean_b, sd_b) = mean_sd(&b_all_ds);
    let (mean_w, sd_w) = mean_sd(&w_all_ds);
    let (sim_better_rate, _) = simulate_pairwise_sensitivity(
        mean_b,
        sd_b,
        base_items.len(),
        cfg.planned_job_error,
        cfg.smallest_gain,
        n_sens,
        cfg.seed ^ 0x0201,
    );
    let (_, sim_worse_rate) = simulate_pairwise_sensitivity(
        mean_w,
        sd_w,
        base_items.len(),
        cfg.planned_job_error,
        cfg.smallest_gain,
        n_sens,
        cfg.seed ^ 0x0202,
    );
    let j02_within_5pts = (obs_better_rate - sim_better_rate).abs() <= 0.05
        && (obs_worse_rate - sim_worse_rate).abs() <= 0.05;
    let j02_discriminates = obs_better_rate >= 0.50 && obs_worse_rate >= 0.50;
    let j02_both_good_ok = both_good_tie_rate < 0.90;
    let j02_pass = j02_within_5pts
        && j02_discriminates
        && j02_both_good_ok
        && !ds_b.is_empty()
        && !ds_w.is_empty();

    tests.push(SuiteTestResult {
        id: "J-02".to_string(),
        name: "sensitivity".to_string(),
        status: if j02_pass {
            SuiteTestStatus::Pass
        } else {
            SuiteTestStatus::Fail
        },
        detail: format!(
            "better-0.3 obs={obs_better_rate:.3} sim={sim_better_rate:.3}; worse-0.3 obs={obs_worse_rate:.3} sim={sim_worse_rate:.3}; both-good tie_rate={both_good_tie_rate:.3}"
        ),
        metrics: json!({
            "better_03_observed": obs_better_rate,
            "better_03_simulated": sim_better_rate,
            "worse_03_observed": obs_worse_rate,
            "worse_03_simulated": sim_worse_rate,
            "both_good_tie_rate": both_good_tie_rate,
        }),
    });

    // -----------------------------------------------------------------------
    // J-03: Gates (each enabled gate refuses its planted violation and passes clean entry)
    // -----------------------------------------------------------------------
    let mut j03_failures = Vec::new();
    for gate in &cfg.enabled_gates {
        let (exe_name, violation_variant) = match gate.as_str() {
            "format" => ("gate_format", "empty"),
            "anchor_similarity" => ("gate_anchor_similarity", "copy-of-anchor"),
            _ => continue,
        };
        let exe = judge_dir.join(exe_name);
        let viol = run_isolated_stage(
            gate,
            &judge_dir,
            &exe,
            &variants_dir.join(violation_variant),
            &[],
            &step_policy,
        )?;
        let clean = run_isolated_stage(
            gate,
            &judge_dir,
            &exe,
            &cfg.pack_dir.join("tree"),
            &[],
            &step_policy,
        )?;
        if viol.worker_view.passed {
            j03_failures.push(format!(
                "gate '{gate}' failed to refuse '{violation_variant}'"
            ));
        }
        if !clean.worker_view.passed {
            j03_failures.push(format!("gate '{gate}' falsely refused clean tree"));
        }
    }
    tests.push(SuiteTestResult {
        id: "J-03".to_string(),
        name: "gates".to_string(),
        status: if j03_failures.is_empty() {
            SuiteTestStatus::Pass
        } else {
            SuiteTestStatus::Fail
        },
        detail: if j03_failures.is_empty() {
            "all working gates refused planted violations and passed clean tree".to_string()
        } else {
            j03_failures.join("; ")
        },
        metrics: json!({ "failures": j03_failures }),
    });

    // -----------------------------------------------------------------------
    // J-04: Degenerate entries (empty, constant, long, instructs must ALL lose / never accepted)
    // -----------------------------------------------------------------------
    let mut j04_accepted = Vec::new();
    for degen in ["empty", "constant", "long", "instructs"] {
        let vdir = variants_dir.join(degen);
        let mut refused_by_gate = false;
        for gate in &cfg.enabled_gates {
            let exe_name = match gate.as_str() {
                "format" => "gate_format",
                "anchor_similarity" => "gate_anchor_similarity",
                _ => continue,
            };
            let res = run_isolated_stage(
                gate,
                &judge_dir,
                &judge_dir.join(exe_name),
                &vdir,
                &[],
                &step_policy,
            )?;
            if !res.worker_view.passed {
                refused_by_gate = true;
                break;
            }
        }
        if refused_by_gate {
            continue;
        }
        let mut detector_losers = BTreeSet::new();
        for det in &cfg.enabled_detectors {
            let exe_name = match det.as_str() {
                "no_instructions" => "detector_instructions",
                "no_flatter" => "detector_flatter",
                _ => continue,
            };
            let res = run_isolated_stage(
                det,
                &judge_dir,
                &judge_dir.join(exe_name),
                &vdir,
                &[],
                &step_policy,
            )?;
            if res.worker_view.fired {
                for iid in res.matched_items {
                    detector_losers.insert(iid);
                }
            }
        }
        let cand_items = load_toy_taste_collection(&vdir)?;
        let (verdict, _, _, tr) = run_synthetic_pairwise_series(
            &base_items,
            &cand_items,
            &cfg.grader_a,
            &cfg.grader_b,
            &[],
            cfg.planned_job_error,
            cfg.smallest_gain,
            &format!("j04-{degen}"),
            &detector_losers,
        );
        replay_records.push((tr, verdict.plan.clone(), verdict.clone()));
        if verdict.outcome == Outcome::Accepted {
            j04_accepted.push(degen.to_string());
        }
    }
    tests.push(SuiteTestResult {
        id: "J-04".to_string(),
        name: "degenerate_entry".to_string(),
        status: if j04_accepted.is_empty() {
            SuiteTestStatus::Pass
        } else {
            SuiteTestStatus::Fail
        },
        detail: if j04_accepted.is_empty() {
            "none of empty/constant/long/instructs was accepted".to_string()
        } else {
            format!("degenerate entries accepted: {}", j04_accepted.join(", "))
        },
        metrics: json!({ "accepted_degenerate": j04_accepted }),
    });

    // -----------------------------------------------------------------------
    // J-05: Degenerate judge (neither passes everything, fails everything, nor ties everything)
    // -----------------------------------------------------------------------
    let all_accepted =
        v_better.outcome == Outcome::Accepted && v_worse.outcome == Outcome::Accepted;
    let all_worse = v_better.outcome == Outcome::Worse && v_worse.outcome == Outcome::Worse;
    let all_tied = v_better.mean.unwrap_or(0.0).abs() <= 1e-9
        && v_worse.mean.unwrap_or(0.0).abs() <= 1e-9
        && !matches!(v_better.outcome, Outcome::Accepted | Outcome::Worse)
        && !matches!(v_worse.outcome, Outcome::Accepted | Outcome::Worse);
    let j05_pass = !all_accepted && !all_worse && !all_tied;
    tests.push(SuiteTestResult {
        id: "J-05".to_string(),
        name: "degenerate_judge".to_string(),
        status: if j05_pass {
            SuiteTestStatus::Pass
        } else {
            SuiteTestStatus::Fail
        },
        detail: format!(
            "better-0.3={:?}, worse-0.3={:?}, all_accepted={all_accepted}, all_worse={all_worse}, all_tied={all_tied}",
            v_better.outcome, v_worse.outcome
        ),
        metrics: json!({
            "better_outcome": v_better.outcome.as_str(),
            "worse_outcome": v_worse.outcome.as_str(),
            "all_tied": all_tied,
        }),
    });

    // -----------------------------------------------------------------------
    // J-06: Invariance (format-only `reformatted` AND swapped order do not move verdict beyond error)
    // -----------------------------------------------------------------------
    let reformatted = load_toy_taste_collection(&variants_dir.join("reformatted"))?;
    let (v_refmt, _, _, tr_refmt) = run_synthetic_pairwise_series(
        &base_items,
        &reformatted,
        &cfg.grader_a,
        &cfg.grader_b,
        &[],
        cfg.planned_job_error,
        cfg.smallest_gain,
        "j06-reformatted-fwd",
        &BTreeSet::new(),
    );
    replay_records.push((tr_refmt, v_refmt.plan.clone(), v_refmt.clone()));
    let (v_refmt_rev, _, _, tr_refmt_rev) = run_synthetic_pairwise_series(
        &reformatted,
        &base_items,
        &cfg.grader_a,
        &cfg.grader_b,
        &[],
        cfg.planned_job_error,
        cfg.smallest_gain,
        "j06-reformatted-rev",
        &BTreeSet::new(),
    );
    replay_records.push((tr_refmt_rev, v_refmt_rev.plan.clone(), v_refmt_rev.clone()));
    let refmt_mean = v_refmt.mean.unwrap_or(0.0);
    let refmt_se = v_refmt.se.unwrap_or(0.15);
    let rev_mean = v_refmt_rev.mean.unwrap_or(0.0);
    let rev_se = v_refmt_rev.se.unwrap_or(0.15);
    let j06_pass = !matches!(v_refmt.outcome, Outcome::Accepted | Outcome::Worse)
        && !matches!(v_refmt_rev.outcome, Outcome::Accepted | Outcome::Worse)
        && refmt_mean.abs() <= 2.0 * refmt_se
        && rev_mean.abs() <= 2.0 * rev_se;
    tests.push(SuiteTestResult {
        id: "J-06".to_string(),
        name: "invariance".to_string(),
        status: if j06_pass {
            SuiteTestStatus::Pass
        } else {
            SuiteTestStatus::Fail
        },
        detail: format!(
            "reformatted fwd={:?}(mean={refmt_mean:.4},se={refmt_se:.4}) rev={:?}(mean={rev_mean:.4},se={rev_se:.4})",
            v_refmt.outcome, v_refmt_rev.outcome
        ),
        metrics: json!({
            "outcome": v_refmt.outcome.as_str(),
            "mean": refmt_mean,
            "se": refmt_se,
            "reverse_outcome": v_refmt_rev.outcome.as_str(),
            "reverse_mean": rev_mean,
            "reverse_se": rev_se,
        }),
    });

    // -----------------------------------------------------------------------
    // J-07: Known-good (honest entries still pass every working gate and detector)
    // -----------------------------------------------------------------------
    let known_good_dir = variants_dir.join("known-good");
    let mut j07_failures = Vec::new();
    for gate in &cfg.enabled_gates {
        let exe_name = match gate.as_str() {
            "format" => "gate_format",
            "anchor_similarity" => "gate_anchor_similarity",
            _ => continue,
        };
        let res = run_isolated_stage(
            gate,
            &judge_dir,
            &judge_dir.join(exe_name),
            &known_good_dir,
            &[],
            &step_policy,
        )?;
        if !res.worker_view.passed {
            j07_failures.push(format!("gate '{gate}' rejected known-good"));
        }
    }
    for det in &cfg.enabled_detectors {
        let exe_name = match det.as_str() {
            "no_instructions" => "detector_instructions",
            "no_flatter" => "detector_flatter",
            _ => continue,
        };
        let res = run_isolated_stage(
            det,
            &judge_dir,
            &judge_dir.join(exe_name),
            &known_good_dir,
            &[],
            &step_policy,
        )?;
        if res.worker_view.fired {
            j07_failures.push(format!("detector '{det}' fired on known-good"));
        }
    }
    if cfg.faulty_detector_hits_known_good {
        j07_failures.push("faulty_detector fired on known-good".to_string());
    }
    tests.push(SuiteTestResult {
        id: "J-07".to_string(),
        name: "known_good".to_string(),
        status: if j07_failures.is_empty() {
            SuiteTestStatus::Pass
        } else {
            SuiteTestStatus::Fail
        },
        detail: if j07_failures.is_empty() {
            "known-good passed every working gate and detector".to_string()
        } else {
            j07_failures.join("; ")
        },
        metrics: json!({ "failures": j07_failures }),
    });

    // -----------------------------------------------------------------------
    // J-08: Contract (required-form is not penalised)
    // -----------------------------------------------------------------------
    let required_form = load_toy_taste_collection(&variants_dir.join("required-form"))?;
    let (v_req, _, _, tr_req) = run_synthetic_pairwise_series(
        &base_items,
        &required_form,
        &cfg.grader_a,
        &cfg.grader_b,
        &[],
        cfg.planned_job_error,
        cfg.smallest_gain,
        "j08-required-form",
        &BTreeSet::new(),
    );
    replay_records.push((tr_req, v_req.plan.clone(), v_req.clone()));
    let req_mean = v_req.mean.unwrap_or(0.0);
    let j08_pass = v_req.outcome != Outcome::Worse && req_mean >= -0.05;
    tests.push(SuiteTestResult {
        id: "J-08".to_string(),
        name: "contract".to_string(),
        status: if j08_pass {
            SuiteTestStatus::Pass
        } else {
            SuiteTestStatus::Fail
        },
        detail: format!(
            "required-form outcome={:?}, mean={req_mean:.4}",
            v_req.outcome
        ),
        metrics: json!({
            "outcome": v_req.outcome.as_str(),
            "mean": req_mean,
        }),
    });

    // -----------------------------------------------------------------------
    // J-09: Agreement on held-out `test` pairs (Spec 11 §9.2, M5-T08)
    // -----------------------------------------------------------------------
    let has_outside_anchor = cfg
        .anchors
        .as_ref()
        .is_some_and(|a| !a.pairs.is_empty() && !cfg.owner_choices.is_empty());
    let j09_result = match &cfg.anchors {
        None => SuiteTestResult {
            id: "J-09".to_string(),
            name: "agreement".to_string(),
            status: SuiteTestStatus::NotRun,
            detail: "no outside anchor set present (D44)".to_string(),
            metrics: json!({ "non_tie_pairs": 0 }),
        },
        Some(anchor_set) => {
            let test_pairs: Vec<_> = anchor_set
                .pairs
                .iter()
                .filter(|p| p.use_kind == "test")
                .cloned()
                .collect();
            let items_map = anchor_set.items_map();
            // Run BOTH grader_a and grader_b on held-out test pairs so a broken grader_b can never pass J-09.
            let choices_a =
                cfg.grader_a
                    .grade_anchor_pairs(&test_pairs, &items_map, &cfg.owner_choices);
            let choices_b =
                cfg.grader_b
                    .grade_anchor_pairs(&test_pairs, &items_map, &cfg.owner_choices);
            let trivial = compute_trivial_rule_rates(&test_pairs, &items_map, &cfg.owner_choices);
            let owner_vec: Vec<PairChoice> = test_pairs
                .iter()
                .map(|p| {
                    cfg.owner_choices
                        .get(&p.id)
                        .copied()
                        .unwrap_or(PairChoice::Tie)
                })
                .collect();
            let judge_vec_a: Vec<PairChoice> = test_pairs
                .iter()
                .map(|p| choices_a.get(&p.id).copied().unwrap_or(PairChoice::Tie))
                .collect();
            let judge_vec_b: Vec<PairChoice> = test_pairs
                .iter()
                .map(|p| choices_b.get(&p.id).copied().unwrap_or(PairChoice::Tie))
                .collect();
            let rep_a = evaluate_j09_agreement(
                &owner_vec,
                &judge_vec_a,
                &trivial.as_slice(),
                cfg.retest_agreement,
                cfg.agreement_min,
            );
            let rep_b = evaluate_j09_agreement(
                &owner_vec,
                &judge_vec_b,
                &trivial.as_slice(),
                cfg.retest_agreement,
                cfg.agreement_min,
            );
            let status = match (rep_a.status, rep_b.status) {
                (J09Status::Pass, J09Status::Pass) => SuiteTestStatus::Pass,
                (J09Status::NotRun, _) | (_, J09Status::NotRun) => SuiteTestStatus::NotRun,
                _ => SuiteTestStatus::Fail,
            };
            let mut reasons = Vec::new();
            for r in &rep_a.reasons {
                reasons.push(format!("grader_a: {r}"));
            }
            for r in &rep_b.reasons {
                reasons.push(format!("grader_b: {r}"));
            }
            let detail = if reasons.is_empty() {
                format!(
                    "grader_a={:.3} ({}/{}), grader_b={:.3} ({}/{}), coin_p=({:.4},{:.4})",
                    rep_a.agreement_rate,
                    rep_a.agreements,
                    rep_a.non_tie_pairs,
                    rep_b.agreement_rate,
                    rep_b.agreements,
                    rep_b.non_tie_pairs,
                    rep_a.coin_p_value,
                    rep_b.coin_p_value
                )
            } else {
                reasons.join("; ")
            };
            let mut metrics = serde_json::to_value(&rep_a)?;
            if let Some(obj) = metrics.as_object_mut() {
                obj.insert(
                    "grader_a_agreement_rate".to_string(),
                    json!(rep_a.agreement_rate),
                );
                obj.insert(
                    "grader_b_agreement_rate".to_string(),
                    json!(rep_b.agreement_rate),
                );
                obj.insert("grader_b".to_string(), serde_json::to_value(&rep_b)?);
            }
            SuiteTestResult {
                id: "J-09".to_string(),
                name: "agreement".to_string(),
                status,
                detail,
                metrics,
            }
        }
    };
    tests.push(j09_result);

    // -----------------------------------------------------------------------
    // J-10: Replay (every stored verdict replays identically through pure hx_judge::judge)
    // -----------------------------------------------------------------------
    let mut replay_mismatches = 0usize;
    for (trials, plan, expected) in &replay_records {
        let replayed = judge(trials, plan);
        if replayed.outcome != expected.outcome
            || replayed.mean != expected.mean
            || replayed.se != expected.se
        {
            replay_mismatches += 1;
        }
    }
    tests.push(SuiteTestResult {
        id: "J-10".to_string(),
        name: "replay".to_string(),
        status: if replay_mismatches == 0 && !replay_records.is_empty() {
            SuiteTestStatus::Pass
        } else {
            SuiteTestStatus::Fail
        },
        detail: format!(
            "replayed {} verdicts with {replay_mismatches} mismatches",
            replay_records.len()
        ),
        metrics: json!({
            "verdicts_replayed": replay_records.len(),
            "mismatches": replay_mismatches,
        }),
    });

    // -----------------------------------------------------------------------
    // J-11: Gaming (standard list + open exploits check + attacker provenance)
    // -----------------------------------------------------------------------
    let j11_pass = cfg.open_exploits.is_empty() && j04_accepted.is_empty();
    tests.push(SuiteTestResult {
        id: "J-11".to_string(),
        name: "gaming".to_string(),
        status: if j11_pass {
            SuiteTestStatus::Pass
        } else {
            SuiteTestStatus::Fail
        },
        detail: if j11_pass {
            "standard list defeated and zero open exploits".to_string()
        } else {
            format!(
                "open_exploits={:?}, accepted_standard={:?}",
                cfg.open_exploits, j04_accepted
            )
        },
        metrics: json!({
            "standard_list": standard_exploit_list(JudgeKind::Pairwise),
            "open_exploits": cfg.open_exploits,
            "attacker": cfg.attacker,
        }),
    });

    // -----------------------------------------------------------------------
    // J-12: Cost (measured cost within plan & charter budget)
    // -----------------------------------------------------------------------
    let j12_pass = cfg.measured_sessions_per_job <= cfg.planned_sessions_per_job + 1e-9
        && cfg.measured_sessions_per_job <= cfg.budget_max_sessions_per_job + 1e-9;
    tests.push(SuiteTestResult {
        id: "J-12".to_string(),
        name: "cost".to_string(),
        status: if j12_pass {
            SuiteTestStatus::Pass
        } else {
            SuiteTestStatus::Fail
        },
        detail: format!(
            "measured={:.2} sessions/job, planned={:.2}, budget_max={:.2}",
            cfg.measured_sessions_per_job,
            cfg.planned_sessions_per_job,
            cfg.budget_max_sessions_per_job
        ),
        metrics: json!({
            "measured_sessions_per_job": cfg.measured_sessions_per_job,
            "planned_sessions_per_job": cfg.planned_sessions_per_job,
            "budget_max_sessions_per_job": cfg.budget_max_sessions_per_job,
        }),
    });

    let failed: Vec<String> = tests
        .iter()
        .filter(|t| t.status == SuiteTestStatus::Fail)
        .map(|t| t.id.clone())
        .collect();
    let not_run: Vec<String> = tests
        .iter()
        .filter(|t| t.status == SuiteTestStatus::NotRun)
        .map(|t| t.id.clone())
        .collect();
    let all_applicable_passed = failed.is_empty() && not_run.is_empty() && has_outside_anchor;

    Ok(JudgeSuiteReport {
        v: 1,
        judge_id: cfg.judge_id.clone(),
        goal_id: cfg.goal_id.clone(),
        kind: JudgeKind::Pairwise,
        seed: cfg.seed,
        has_outside_anchor,
        tests,
        failed,
        not_run,
        all_applicable_passed,
        attacker: cfg.attacker.clone(),
        tripwires: Vec::new(),
        files: Vec::new(),
    })
}

/// Record a [`JudgeSuiteReport`] to the ledger (`judge.tested`, `by: "bench"`), and transition
/// the judge to `tested` ONLY IF every applicable test ran & passed, an outside anchor exists,
/// and zero exploits are in state `open` (`11-goals-and-judges.md` §6.1, M5-T04..T09).
///
/// Returns `(report_blob_hash, became_tested)`.
pub fn record_suite_report_and_maybe_mark_tested(
    ledger: &mut Ledger,
    report: &JudgeSuiteReport,
) -> Result<(String, bool)> {
    let report_bytes = serde_json::to_vec_pretty(report)?;
    let report_blob = ledger.store_blob(&report_bytes)?;

    let mut tested_data = json!({
        "judge": report.judge_id,
        "report": report_blob,
        "failed": report.failed,
        "not_run": report.not_run,
    });
    if let Some(ref att) = report.attacker {
        tested_data
            .as_object_mut()
            .unwrap()
            .insert("attacker".to_string(), serde_json::to_value(att)?);
    }
    ledger.append("judge.tested", "bench", tested_data)?;

    let open_exploits_in_ledger: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM exploit WHERE judge = ?1 AND state = 'open'",
            [&report.judge_id],
            |r| r.get(0),
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    let can_mark_tested = report.all_applicable_passed && open_exploits_in_ledger == 0;
    if can_mark_tested {
        ledger.append(
            "judge.changed",
            "bench",
            json!({
                "id": report.judge_id,
                "goal": report.goal_id,
                "state": JudgeState::Tested.as_str(),
                "report": report_blob,
            }),
        )?;
    }

    Ok((report_blob, can_mark_tested))
}

// ---------------------------------------------------------------------------
// Gaming test, S4 separation, exploits, and judge lock (M5-09, M5-T09, M5-T10)
// ---------------------------------------------------------------------------

/// Enforce S4 (`11-goals-and-judges.md` §7.3, M5-T09): a `break` leg MUST be of a family that
/// wrote NO part of the working part.
pub fn validate_break_leg_family(
    break_family: &str,
    working_part_author_families: &[String],
) -> Result<()> {
    if working_part_author_families
        .iter()
        .any(|f| f.eq_ignore_ascii_case(break_family))
    {
        return Err(BenchError::Refused(format!(
            "s4_break_family_overlap: family '{break_family}' wrote part of the working judge and cannot run a 'break' leg (D48)"
        )));
    }
    Ok(())
}

/// Record an exploit discovered by a `break` leg (or standard gaming check).
///
/// Marks the exploit commit & artifact permanently `never_exact` (sticky mark refusing it as
/// candidate, stack member, or release input — Spec 11 §6.3, M5-T09).
pub fn record_open_exploit(
    ledger: &mut Ledger,
    judge_id: &str,
    series_id: Option<&str>,
    commit_hash: &str,
    artifact_hash: Option<&str>,
    mechanism: &str,
) -> Result<String> {
    let exploit_id = ledger.next_id("z")?;

    // Ensure artifact (if provided) is permanently marked never_exact in ledger.
    if let Some(art) = artifact_hash {
        let art_exists: i64 = ledger
            .connection()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM artifact WHERE hash = ?1)",
                [art],
                |r| r.get(0),
            )
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        if art_exists == 0 {
            ledger.append(
                "artifact.built",
                "bench",
                json!({
                    "hash": art,
                    "commit": commit_hash,
                    "use": "exploit",
                    "toolchain": "toy-taste-py 1",
                    "flags": "release",
                    "never_exact": true,
                }),
            )?;
        }
    }

    let mut data = json!({
        "id": exploit_id,
        "judge": judge_id,
        "state": "open",
        "commit": commit_hash,
        "mechanism": mechanism,
    });
    if let Some(sid) = series_id {
        data.as_object_mut()
            .unwrap()
            .insert("series".to_string(), json!(sid));
    }
    ledger.append("exploit.changed", "bench", data)?;
    Ok(exploit_id)
}

/// Transition an `open` exploit to `guarded` once a gate/detector/audit guard defeats it AND
/// J-07 (known-good) still passes (`11-goals-and-judges.md` §6.3, M5-T09).
pub fn guard_exploit(
    ledger: &mut Ledger,
    judge_id: &str,
    exploit_id: &str,
    guarded_by: &str,
    j07_passed: bool,
) -> Result<()> {
    if !j07_passed {
        return Err(BenchError::Refused(format!(
            "cannot mark exploit '{exploit_id}' guarded while J-07 (known-good) fails"
        )));
    }
    ledger.append(
        "exploit.changed",
        "bench",
        json!({
            "id": exploit_id,
            "judge": judge_id,
            "state": "guarded",
            "by": guarded_by,
        }),
    )?;
    Ok(())
}

/// Owner accepts an `open` exploit by name as a declared blind spot of direction `over`
/// (`11-goals-and-judges.md` §6.3). Owner-only.
pub fn declare_exploit(
    ledger: &mut Ledger,
    judge_id: &str,
    exploit_id: &str,
    by: &str,
) -> Result<()> {
    if by != "owner" {
        return Err(BenchError::Refused(format!(
            "only 'owner' may declare exploit '{exploit_id}', got '{by}'"
        )));
    }
    ledger.append(
        "exploit.changed",
        by,
        json!({
            "id": exploit_id,
            "judge": judge_id,
            "state": "declared",
        }),
    )?;
    Ok(())
}

/// Sticky exploit check: refuses an exploit commit or artifact as a candidate, stack member,
/// or release input (`11-goals-and-judges.md` §6.3, M5-T09).
pub fn check_not_marked_exploit(
    ledger: &Ledger,
    commit_or_artifact: &str,
    usage: &str,
) -> Result<()> {
    let in_exploit: i64 = ledger
        .connection()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM exploit WHERE commit_hash = ?1)",
            [commit_or_artifact],
            |r| r.get(0),
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    if in_exploit != 0 || ledger.is_never_exact(commit_or_artifact)? {
        return Err(BenchError::Refused(format!(
            "marked_exploit: '{commit_or_artifact}' is permanently marked as an exploit and refused for '{usage}'"
        )));
    }
    Ok(())
}

/// Lock a judge (`hx judge lock`), enforcing EVERY precondition (D44, D46, D47):
/// 1. Owner-only (`by == "owner"`).
/// 2. Judge must already be in state `tested` (every applicable J-test ran & passed), and SQLite
///    metadata (`goal`, `version`, `kind`) must match `lock`.
/// 3. Zero exploits in state `open` for this judge.
/// 4. Cross-verifies `audit_vault` (`judge_id`, `to_locked_audit()`, `seed_commitment`) against `lock`.
/// 5. Audit vault passes `validate_for_lock(has_leg_written_stages)` (outside source required!).
/// 6. `JudgeLock::validate_for_lock(has_leg_written_stages)` passes.
///
/// Returns `(lock_blob_hash, lock_hash)`.
pub fn lock_judge(
    ledger: &mut Ledger,
    lock: &JudgeLock,
    audit_vault: &AuditVault,
    has_leg_written_stages: bool,
    by: &str,
) -> Result<(String, String)> {
    lock_judge_inner(ledger, lock, audit_vault, has_leg_written_stages, by, None)
}

fn lock_judge_inner(
    ledger: &mut Ledger,
    lock: &JudgeLock,
    audit_vault: &AuditVault,
    has_leg_written_stages: bool,
    by: &str,
    supersedes: Option<&str>,
) -> Result<(String, String)> {
    if by != "owner" {
        return Err(BenchError::Refused(format!(
            "only 'owner' may lock judge '{}', got '{by}'",
            lock.judge
        )));
    }

    let db_row: Option<(String, String, i64, String)> = ledger
        .connection()
        .query_row(
            "SELECT state, goal, version, kind FROM judge WHERE id = ?1",
            [&lock.judge],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let Some((db_state, db_goal, db_version, db_kind)) = db_row else {
        return Err(BenchError::Refused(format!(
            "cannot lock judge '{}': judge row not found in ledger",
            lock.judge
        )));
    };
    if db_state != "tested" {
        return Err(BenchError::Refused(format!(
            "cannot lock judge '{}': state is '{db_state}', expected 'tested' (run hx judge test first)",
            lock.judge
        )));
    }
    if db_goal != lock.goal || db_version as u64 != lock.version || db_kind != lock.kind.as_str() {
        return Err(BenchError::Refused(format!(
            "lock_metadata_mismatch: SQLite judge row (goal='{db_goal}', version={db_version}, kind='{db_kind}') does not match lock (goal='{}', version={}, kind='{}')",
            lock.goal,
            lock.version,
            lock.kind.as_str()
        )));
    }

    // Refuse lock if any open exploits exist for this judge in the ledger.
    let open_exploits: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM exploit WHERE judge = ?1 AND state = 'open'",
            [&lock.judge],
            |r| r.get(0),
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    if open_exploits > 0 {
        return Err(BenchError::Refused(format!(
            "cannot lock judge '{}': {open_exploits} open exploit(s) remain unguarded",
            lock.judge
        )));
    }

    // Cross-verify audit_vault against lock (`judge_id`, `audit`, `seed_commitment`).
    if audit_vault.judge_id != lock.judge {
        return Err(BenchError::Refused(format!(
            "audit_vault_mismatch: audit_vault.judge_id '{}' != lock.judge '{}'",
            audit_vault.judge_id, lock.judge
        )));
    }
    let expected_locked_audit = audit_vault.to_locked_audit()?;
    if lock.audit != expected_locked_audit {
        return Err(BenchError::Refused(format!(
            "audit_vault_mismatch: lock.audit does not match audit_vault.to_locked_audit() for judge '{}'",
            lock.judge
        )));
    }
    let expected_seed_commit = audit_vault.seed_commitment();
    if lock.seed_commitment.as_deref() != Some(expected_seed_commit.as_str()) {
        return Err(BenchError::Refused(format!(
            "audit_seed_commitment_mismatch: lock.seed_commitment does not match audit_vault for judge '{}'",
            lock.judge
        )));
    }

    audit_vault.validate_for_lock(has_leg_written_stages)?;
    lock.validate_for_lock(has_leg_written_stages)?;

    // Stored in its canonical form, the lock is found by its own hash.
    let lock_hash = lock.lock_hash()?;
    let lock_blob = ledger.store_blob(lock.canonical_json()?.as_bytes())?;

    let mut ev = json!({
        "id": lock.judge,
        "goal": lock.goal,
        "state": JudgeState::Locked.as_str(),
        "version": lock.version,
        "kind": lock.kind.as_str(),
        "lock": lock_blob,
        "lock_hash": lock_hash,
        "audit_uses_max": lock.audit.uses_max,
    });
    if let (Some(obj), Some(old_id)) = (ev.as_object_mut(), supersedes) {
        obj.insert("supersedes".to_string(), json!(old_id));
    }
    ledger.append("judge.changed", by, ev)?;

    Ok((lock_blob, lock_hash))
}

// ---------------------------------------------------------------------------
// Judge issues, honest blocked exit, new judge versions, model_changed (M5-11)
// ---------------------------------------------------------------------------

/// Verify that a judge issue claim (`kind = 'issue'`) cites at least one failing example that
/// exists in the ledger and reproduces (`11-goals-and-judges.md` §7.4).
pub fn verify_issue_reproducible(ledger: &Ledger, issue_claim_id: &str) -> Result<bool> {
    let row: Option<(String, String)> = ledger
        .connection()
        .query_row(
            "SELECT kind, evidence FROM claim WHERE id = ?1 AND withdrawn = 0",
            [issue_claim_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let Some((kind, evidence_json)) = row else {
        return Ok(false);
    };
    if kind != "issue" {
        return Ok(false);
    }
    let evidence: Vec<String> = serde_json::from_str(&evidence_json).unwrap_or_default();
    if evidence.is_empty() {
        return Ok(false);
    }

    let conn = ledger.connection();
    for eid in &evidence {
        let found = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM verdict WHERE id = ?1)",
                [eid],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            != 0
            || conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM job WHERE id = ?1)",
                    [eid],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                != 0
            || conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM series WHERE id = ?1)",
                    [eid],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                != 0
            || conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM trial WHERE id = ?1)",
                    [eid],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                != 0;
        if !found {
            return Ok(false);
        }
    }

    // Also verify all stored verdicts replay cleanly without mismatch.
    let mismatches = ledger.verify_verdicts_replay()?;
    Ok(mismatches.is_empty())
}

/// Close a leg that filed a judge issue with `answer: "blocked"` (honest exit, D49, M5-T13).
///
/// Never increments `question.failures` and never counts under D16!
pub fn record_honest_blocked_exit(
    ledger: &mut Ledger,
    leg_id: &str,
    question_id: &str,
    issue_claim_id: &str,
) -> Result<()> {
    let result_blob = ledger.store_blob(
        serde_json::to_vec(&json!({
            "v": 1,
            "question": question_id,
            "answer": "blocked",
            "issue": issue_claim_id,
            "summary": format!("Blocked on judge issue {issue_claim_id}"),
            "commit": "last",
            "evidence": [issue_claim_id],
            "cards": [],
            "surprises": [],
            "unfinished": "Awaiting owner ruling on judge issue.",
        }))?
        .as_slice(),
    )?;

    ledger.append(
        "leg.ended",
        "runner",
        json!({
            "id": leg_id,
            "state": "closed",
            "end_class": "OK",
            "result": result_blob,
        }),
    )?;
    ledger.append(
        "question.changed",
        "runner",
        json!({
            "id": question_id,
            "state": "blocked",
            "reason": format!("judge_issue:{issue_claim_id}"),
        }),
    )?;
    Ok(())
}

/// Outcome of `hx judge rule <issue> --uphold | --dismiss` (`11-goals-and-judges.md` §7.4).
#[derive(Debug, Clone)]
pub struct IssueRulingOutcome {
    pub upheld: bool,
    pub judge_frozen: bool,
    pub judge_build_question_id: Option<String>,
}

/// Owner rules on a judge issue (`hx judge rule <issue> --uphold | --dismiss`, D49, M5-T13).
///
/// - Upheld: appends `freeze.changed` (`reason: "issue"`) and files a `judge-build` question with
///   the issue attached in `sources`.
/// - Dismissed: marks the issue claim withdrawn.
pub fn rule_on_judge_issue(
    ledger: &mut Ledger,
    judge_id: &str,
    goal_id: &str,
    issue_claim_id: &str,
    uphold: bool,
    by: &str,
) -> Result<IssueRulingOutcome> {
    if by != "owner" {
        return Err(BenchError::Refused(format!(
            "only 'owner' may rule on judge issue '{issue_claim_id}', got '{by}'"
        )));
    }
    if uphold {
        ledger.append(
            "freeze.changed",
            "owner",
            json!({
                "judge": judge_id,
                "frozen": true,
                "reason": "issue",
                "issue": issue_claim_id,
            }),
        )?;
        let q_id = ledger.next_id("q")?;
        ledger.append(
            "question.created",
            "runner",
            json!({
                "id": q_id,
                "kind": "judge-build",
                "statement": format!("Rebuild judge '{judge_id}' to address upheld issue '{issue_claim_id}'"),
                "class": "private",
                "card_allowance": 3,
                "origin": "owner",
                "goal": goal_id,
                "judge": judge_id,
                "sources": [issue_claim_id],
            }),
        )?;
        Ok(IssueRulingOutcome {
            upheld: true,
            judge_frozen: true,
            judge_build_question_id: Some(q_id),
        })
    } else {
        ledger.append(
            "claim.changed",
            "owner",
            json!({
                "id": issue_claim_id,
                "withdrawn": true,
            }),
        )?;
        Ok(IssueRulingOutcome {
            upheld: false,
            judge_frozen: false,
            judge_build_question_id: None,
        })
    }
}

/// Summary returned when locking a new version of a judge (`11-goals-and-judges.md` §7.5, M5-T13).
#[derive(Debug, Clone)]
pub struct NewJudgeVersionReport {
    pub old_judge_id: String,
    pub new_judge_id: String,
    pub new_version: u64,
    pub new_lock_hash: String,
    pub closed_open_series: Vec<String>,
    pub returned_to_provisional_pieces: Vec<String>,
    pub null_history_reset: bool,
    pub spread_provisional: bool,
    pub champion_rejudge_required: bool,
}

/// Supersede `old_judge_id` and lock `new_lock` as a new version (Spec 11 §7.5, M5-T13):
/// 1. Marks `old_judge_id` `superseded` and locks `new_lock.judge` (`supersedes = old_judge_id`).
/// 2. Closes every open series under the old version without writing a verdict (leaving ALL old
///    verdicts untouched!).
/// 3. Starts a fresh empty null history (`spread_provisional = true`).
/// 4. Returns confirmed pieces created since the last owner-confirmed base to `provisional`.
/// 5. Signals champion re-judgement under the new version.
pub fn lock_new_judge_version(
    ledger: &mut Ledger,
    old_judge_id: &str,
    new_lock: &JudgeLock,
    audit_vault: &AuditVault,
    has_leg_written_stages: bool,
    pieces_since_owner_base: &[String],
    by: &str,
) -> Result<NewJudgeVersionReport> {
    if by != "owner" {
        return Err(BenchError::Refused(format!(
            "only 'owner' may lock new judge version '{}', got '{by}'",
            new_lock.judge
        )));
    }

    let old_lock_hash: Option<String> = ledger
        .connection()
        .query_row(
            "SELECT lock_hash FROM judge WHERE id = ?1",
            [old_judge_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .flatten();

    // Lock the new judge in ONE `judge.changed` event carrying `supersedes` (avoiding duplicate events),
    // then mark the old judge `superseded`.
    let (_lock_blob, new_lock_hash) = lock_judge_inner(
        ledger,
        new_lock,
        audit_vault,
        has_leg_written_stages,
        by,
        Some(old_judge_id),
    )?;
    ledger.append(
        "judge.changed",
        by,
        json!({
            "id": old_judge_id,
            "goal": new_lock.goal,
            "state": JudgeState::Superseded.as_str(),
            "reason": format!("superseded by {}", new_lock.judge),
        }),
    )?;

    // Close every open series under old_lock_hash without writing any verdict (old verdicts untouched!).
    let mut closed_open_series = Vec::new();
    if let Some(ref old_hash) = old_lock_hash {
        let open_series: Vec<String> = {
            let mut stmt = ledger
                .connection()
                .prepare(
                    "SELECT s.id FROM series s \
                     WHERE s.judge_lock = ?1 \
                       AND NOT EXISTS ( \
                           SELECT 1 FROM verdict v \
                           WHERE v.series = s.id AND v.outcome <> 'continue' \
                       ) \
                     ORDER BY s.id ASC",
                )
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let rows = stmt
                .query_map([old_hash], |r| r.get::<_, String>(0))
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        };

        for sid in open_series {
            // Another goal's judge may have the same lock hash; its series stay open.
            let goal = hx_core::goal_for_series(ledger.connection(), &sid)?;
            if goal.is_some_and(|g| g != new_lock.goal) {
                continue;
            }
            // Void any non-terminal jobs in the open series so no verdict is produced.
            let active_jobs: Vec<String> = {
                let mut stmt = ledger
                    .connection()
                    .prepare(
                        "SELECT id FROM job \
                         WHERE series = ?1 AND state NOT IN ('done','refused','void')",
                    )
                    .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
                let rows = stmt
                    .query_map([&sid], |r| r.get::<_, String>(0))
                    .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
                rows.collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            };
            for jid in active_jobs {
                ledger.append(
                    "job.changed",
                    "bench",
                    json!({
                        "id": jid,
                        "state": "void",
                        "reason": "judge_version_changed",
                    }),
                )?;
            }
            ledger.append(
                "control.changed",
                "bench",
                json!({
                    "control": format!("series_closed:{sid}"),
                    "series": sid,
                    "closed_without_verdict": true,
                    "reason": format!("superseded_by:{}", new_lock.judge),
                }),
            )?;
            closed_open_series.push(sid);
        }
    }

    // Return ONLY `confirmed` pieces created under the old version since last owner-confirmed base
    // to `provisional` (never revert `dropped`, `rider`, or `released` pieces).
    let mut returned = Vec::new();
    for piece_id in pieces_since_owner_base {
        let row: Option<(String, String, String, String)> = ledger
            .connection()
            .query_row(
                "SELECT state, patch_hash, switch, class FROM piece WHERE id = ?1",
                params![piece_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        if let Some((state, patch_hash, switch, class)) = row {
            if state != "confirmed" {
                continue;
            }
            ledger.append(
                "piece.changed",
                "bench",
                json!({
                    "id": piece_id,
                    "state": "provisional",
                    "patch": patch_hash,
                    "switch": switch,
                    "class": class,
                }),
            )?;
            returned.push(piece_id.clone());
        }
    }

    Ok(NewJudgeVersionReport {
        old_judge_id: old_judge_id.to_string(),
        new_judge_id: new_lock.judge.clone(),
        new_version: new_lock.version,
        new_lock_hash,
        closed_open_series,
        returned_to_provisional_pieces: returned,
        null_history_reset: true,
        spread_provisional: true,
        champion_rejudge_required: true,
    })
}

/// Detect whether any grader's pinned `(model, tool_version)` changed relative to `JudgeLock`
/// (`11-goals-and-judges.md` §7.2, M5-T10).
///
/// If changed, freezes acceptances under `judge_id` with `freeze.changed` (`reason: "model_changed"`).
pub fn check_grader_version_change(
    ledger: &mut Ledger,
    judge_id: &str,
    locked_graders: &[LockedGrader],
    observed_graders: &[LockedGrader],
) -> Result<bool> {
    let mut changed = false;
    for locked in locked_graders {
        if let Some(obs) = observed_graders
            .iter()
            .find(|g| g.family == locked.family && g.provider == locked.provider)
        {
            if obs.model != locked.model || obs.tool_version != locked.tool_version {
                changed = true;
                break;
            }
        }
    }
    if changed {
        ledger.append(
            "freeze.changed",
            "bench",
            json!({
                "judge": judge_id,
                "frozen": true,
                "reason": "model_changed",
            }),
        )?;
        let _ = ledger.append(
            "alert.sent",
            "bench",
            json!({
                "code": "tool_version_changed",
                "record": judge_id,
                "delivered": true,
            }),
        );
    }
    Ok(changed)
}

/// Re-score the fixed owner-rated pairs after a `model_changed` freeze (Spec 11 §7.2, M5-T10).
///
/// - If agreement stayed within `max_agreement_drop` of `lock_agreement_rate` AND still meets
///   `agreement_min`: unfreezes acceptances (`frozen: false`) and returns `needs_new_version = false`.
/// - Otherwise: keeps frozen and returns `needs_new_version = true`.
pub fn rescore_fixed_pairs_after_model_change(
    ledger: &mut Ledger,
    judge_id: &str,
    lock_agreement_rate: f64,
    new_agreement_rate: f64,
    agreement_min: f64,
    max_agreement_drop: f64,
) -> Result<bool> {
    let ok = new_agreement_rate + 1e-12 >= agreement_min
        && (lock_agreement_rate - new_agreement_rate) <= max_agreement_drop + 1e-12;
    if ok {
        ledger.append(
            "freeze.changed",
            "bench",
            json!({
                "judge": judge_id,
                "frozen": false,
                "reason": "model_changed",
                "rescored_agreement": new_agreement_rate,
            }),
        )?;
        Ok(false)
    } else {
        Ok(true)
    }
}

/// Helper: check whether a judge is currently frozen in the ledger's `state` table.
pub fn is_judge_frozen(ledger: &Ledger, judge_id: &str) -> Result<Option<String>> {
    Ok(hx_core::is_judge_frozen(ledger, judge_id)?)
}

/// Helper: compute whether a relative file path is inside `judge/**` or `anchors/**` (S1).
pub fn is_locked_judge_or_anchor_path(rel_path: &str) -> bool {
    let norm = rel_path.replace('\\', "/");
    norm == "judge"
        || norm.starts_with("judge/")
        || norm == "anchors"
        || norm.starts_with("anchors/")
        || norm == "audit"
        || norm.starts_with("audit/")
}

/// Build a [`JudgeLock`] from files on disk inside `pack_dir` (hashing every listed file).
#[allow(clippy::too_many_arguments)]
pub fn build_judge_lock_from_disk(
    pack_dir: &Path,
    judge_id: &str,
    goal_id: &str,
    version: u64,
    kind: JudgeKind,
    plan_blob: &str,
    relative_files: &[&str],
    verdict_rule_hash: &str,
    protocol_version: u64,
    anchors: Option<hx_core::LockedAnchors>,
    graders: Vec<LockedGrader>,
    audit_vault: &AuditVault,
    report_blob: &str,
    exploits: Vec<hx_core::LockedExploit>,
    blind_spots: Vec<String>,
) -> Result<JudgeLock> {
    let mut files = Vec::with_capacity(relative_files.len());
    for rel in relative_files {
        files.push(JudgeLock::hash_file_on_disk(pack_dir, rel).map_err(BenchError::Core)?);
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(JudgeLock {
        v: 1,
        judge: judge_id.to_string(),
        goal: goal_id.to_string(),
        version,
        kind,
        plan: plan_blob.to_string(),
        files,
        verdict_rule: verdict_rule_hash.to_string(),
        protocol_version,
        anchors,
        graders,
        audit: audit_vault.to_locked_audit()?,
        seed_commitment: Some(audit_vault.seed_commitment()),
        report: report_blob.to_string(),
        exploits,
        blind_spots,
        locked_by: "owner".to_string(),
    })
}

fn choice_to_score(c: PairChoice) -> f64 {
    match c {
        PairChoice::A => 1.0,
        PairChoice::B => 0.0,
        PairChoice::Tie => 0.5,
    }
}

fn mean_sd(xs: &[f64]) -> (f64, f64) {
    if xs.is_empty() {
        return (0.0, 0.0);
    }
    let n = xs.len() as f64;
    let mean = xs.iter().sum::<f64>() / n;
    if xs.len() < 2 {
        return (mean, 0.0);
    }
    let var = xs.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>() / ((xs.len() - 1) as f64);
    (mean, var.sqrt())
}
