use hx_judge::{
    backtest_identical_pairs, check_null_freeze, compute_calibration, compute_chance,
    compute_job_error, erf, erfc, evaluate_chance_for_tree, format_backtest_report,
    format_null_resample_report, format_planning_table, judge, normal_cdf, prediction_interval_90,
    resample_null_test, simulate_planning_table, summarize_jobs, ArmRole, CalibrationError,
    ChanceRefusal, FreezeReason, JobErrorSource, JobState, LiveBar, NullResampleConfig, Outcome,
    PanelTreeInput, SimulationConfig, SplitMix64, TreeChanceRequest, TrialInput, VerdictPlan,
};
use std::f64::consts::FRAC_2_SQRT_PI;

/// Helper to build one D20 job (1 lead-in + 4 palindromic rounds) whose pooled difference
/// is exactly `d` and whose `copy - base` is `c`.
fn make_job_trials(job_id: &str, base_level: f64, d: f64, c: f64) -> Vec<TrialInput> {
    let base_score = base_level - 0.5 * c;
    let copy_score = base_level + 0.5 * c;
    let cand_score = base_level + d;

    // 1 lead-in + 4 palindromic rounds: a, (a b c), (c b a), (a b c), (c b a)
    let order = [
        ("a", ArmRole::Base, true),
        ("a", ArmRole::Base, false),
        ("b", ArmRole::Copy, false),
        ("c", ArmRole::Candidate, false),
        ("c", ArmRole::Candidate, false),
        ("b", ArmRole::Copy, false),
        ("a", ArmRole::Base, false),
        ("a", ArmRole::Base, false),
        ("b", ArmRole::Copy, false),
        ("c", ArmRole::Candidate, false),
        ("c", ArmRole::Candidate, false),
        ("b", ArmRole::Copy, false),
        ("a", ArmRole::Base, false),
    ];

    order
        .iter()
        .enumerate()
        .map(|(idx, &(arm, role, lead_in))| {
            let score = if lead_in {
                base_level + 100.0 // Extreme warm-up outlier: must be excluded!
            } else {
                match role {
                    ArmRole::Base => base_score,
                    ArmRole::Copy => copy_score,
                    _ => cand_score,
                }
            };
            TrialInput {
                job_id: job_id.to_string(),
                index: idx as u32,
                arm: arm.to_string(),
                role,
                score,
                lead_in,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: Some(match role {
                    ArmRole::Base | ArmRole::Copy => "hash_base".to_string(),
                    _ => "hash_cand".to_string(),
                }),
                at: Some(format!("2027-01-10T00:{:02}:00Z", idx)),
            }
        })
        .collect()
}

fn make_series_trials(diffs: &[f64]) -> Vec<TrialInput> {
    let mut all = Vec::new();
    for (i, &d) in diffs.iter().enumerate() {
        let job_id = format!("j{:03}", i + 1);
        all.extend(make_job_trials(
            &job_id,
            1500.0,
            d,
            0.04 * ((i as f64) - 1.5),
        ));
    }
    all
}

// ---------------------------------------------------------------------------
// 1. Purity, Determinism, Permutation Invariance
// ---------------------------------------------------------------------------

#[test]
fn judge_is_pure_and_permutation_invariant() {
    let mut trials = make_series_trials(&[0.42, 0.18, 0.36, 0.28]);
    // Add a void job and an interrupted job to ensure ignored_jobs is also permutation-invariant.
    let mut void_job = make_job_trials("j900", 1500.0, 5.0, 0.0);
    for t in &mut void_job {
        t.job_state = JobState::Void;
        t.job_fault = Some("foreign_process".to_string());
    }
    let mut intr_job = make_job_trials("j901", 1500.0, -5.0, 0.0);
    intr_job[3].interrupted = true;
    trials.extend(void_job);
    trials.extend(intr_job);

    let plan = VerdictPlan::default_planned();
    let baseline = judge(&trials, &plan);
    assert_eq!(baseline.outcome, Outcome::Accepted);
    assert_eq!(baseline.jobs, vec!["j001", "j002", "j003", "j004"]);
    assert_eq!(baseline.ignored_jobs.len(), 2);

    let mut rng = SplitMix64::new(0xDEAD_BEEF_CAFE_BABEu64);
    for _ in 0..32 {
        let mut shuffled = trials.clone();
        // Fisher-Yates shuffle with our pure SplitMix64.
        for i in (1..shuffled.len()).rev() {
            let j = rng.next_usize(i + 1);
            shuffled.swap(i, j);
        }
        let v = judge(&shuffled, &plan);
        assert_eq!(v.outcome, baseline.outcome);
        assert_eq!(v.mean.map(f64::to_bits), baseline.mean.map(f64::to_bits));
        assert_eq!(v.se.map(f64::to_bits), baseline.se.map(f64::to_bits));
        assert_eq!(v.jobs, baseline.jobs);
        assert_eq!(v.ignored_jobs, baseline.ignored_jobs);
        assert_eq!(v.spread_provisional, baseline.spread_provisional);
    }

    // Serde round-trip check.
    let json = serde_json::to_string(&baseline).expect("serialize verdict");
    let decoded: hx_judge::Verdict = serde_json::from_str(&json).expect("deserialize verdict");
    assert_eq!(decoded, baseline);
}

// ---------------------------------------------------------------------------
// 2. Exclusions, Pooled Control, Job Error, Provisional Flag
// ---------------------------------------------------------------------------

#[test]
fn excludes_lead_in_interrupted_void_trace_and_non_done_jobs() {
    let mut trials = make_series_trials(&[0.50, 0.50]);

    let mut void_temp = make_job_trials("j_void_temp", 1500.0, -10.0, 0.0);
    for t in &mut void_temp {
        t.job_state = JobState::Void;
        t.job_fault = Some("temperature_gate".to_string());
    }
    trials.extend(void_temp);

    let mut refused = make_job_trials("j_refused", 1500.0, -10.0, 0.0);
    for t in &mut refused {
        t.job_state = JobState::Refused;
    }
    trials.extend(refused);

    let mut trace = make_job_trials("j_trace", 1500.0, 10.0, 0.0);
    for t in &mut trace {
        if t.role == ArmRole::Candidate {
            t.role = ArmRole::Trace;
        }
    }
    trials.extend(trace);

    let mut interrupted = make_job_trials("j_intr", 1500.0, -10.0, 0.0);
    interrupted[5].interrupted = true;
    trials.extend(interrupted);

    let mut incomplete = make_job_trials("j_incomplete", 1500.0, 2.0, 0.0);
    incomplete.retain(|t| t.role != ArmRole::Copy);
    trials.extend(incomplete);

    let plan = VerdictPlan::default_planned();
    let v = judge(&trials, &plan);
    assert_eq!(v.outcome, Outcome::Accepted);
    assert_eq!(v.jobs, vec!["j001", "j002"]);
    assert!((v.mean.unwrap() - 0.50).abs() < 1e-12);

    let reasons: Vec<(&str, &str)> = v
        .ignored_jobs
        .iter()
        .map(|ig| (ig.job_id.as_str(), ig.reason.as_str()))
        .collect();
    assert_eq!(
        reasons,
        vec![
            ("j_incomplete", "incomplete_arms"),
            ("j_intr", "interrupted"),
            ("j_refused", "refused"),
            ("j_trace", "trace"),
            ("j_void_temp", "temperature_gate"),
        ]
    );
}

#[test]
fn pooled_control_and_compute_job_error_thresholds() {
    let trials = make_job_trials("j001", 1500.0, 0.35, -0.20);
    let (summaries, ignored) = summarize_jobs(&trials);
    assert!(ignored.is_empty());
    assert_eq!(summaries.len(), 1);
    assert!((summaries[0].d - 0.35).abs() < 1e-12);
    assert!((summaries[0].c - (-0.20)).abs() < 1e-12);

    // < 10 null jobs -> planned, provisional
    let nine = vec![0.1, -0.1, 0.2, -0.2, 0.0, 0.3, -0.3, 0.15, -0.15];
    let est9 = compute_job_error(&nine, 0.25);
    assert_eq!(est9.source, JobErrorSource::Planned);
    assert_eq!(est9.job_error, 0.25);
    assert_eq!(est9.null_jobs, 9);
    assert!(est9.spread_provisional);

    // 10..=19 -> history, provisional
    let mut ten = nine.clone();
    ten.push(0.05);
    let est10 = compute_job_error(&ten, 0.25);
    assert_eq!(est10.source, JobErrorSource::History);
    assert_eq!(est10.null_jobs, 10);
    assert!(est10.spread_provisional);
    // Exact sample SD (divisor n - 1 = 9): mean = 0.005, sum((x - mean)^2) = 0.32725
    let expected_sd10 = (0.32725_f64 / 9.0).sqrt();
    assert!((est10.job_error - expected_sd10).abs() < 1e-12);

    // >= 20 -> history, final (not provisional)
    let mut twenty = ten.clone();
    twenty.extend_from_slice(&ten);
    let est20 = compute_job_error(&twenty, 0.25);
    assert_eq!(est20.source, JobErrorSource::History);
    assert_eq!(est20.null_jobs, 20);
    assert!(!est20.spread_provisional);

    // judge always enforces spread_provisional = plan.null_jobs < 20
    let mut plan = VerdictPlan::default_planned();
    plan.null_jobs = 12;
    plan.spread_provisional = false; // caller set wrong flag
    let v = judge(&make_series_trials(&[0.5, 0.5]), &plan);
    assert!(v.spread_provisional);
    assert!(v.plan.spread_provisional);
}

// ---------------------------------------------------------------------------
// 3. Look Schedule, No One-Job Leak, Spec 04 §8.7 Worked Examples
// ---------------------------------------------------------------------------

#[test]
fn no_one_job_or_between_look_numbers_leaked() {
    let plan = VerdictPlan::default_planned();

    for count in [0usize, 1, 3, 5, 6, 7] {
        let diffs = vec![0.30; count];
        let trials = make_series_trials(&diffs);
        let v = judge(&trials, &plan);
        assert_eq!(v.outcome, Outcome::Continue, "count={count}");
        assert_eq!(v.mean, None, "must not leak mean at count={count}");
        assert_eq!(v.se, None, "must not leak se at count={count}");
    }
}

#[test]
fn spec_04_section_8_7_worked_examples() {
    let mut plan = VerdictPlan::default_planned();
    plan.null_jobs = 20;
    plan.spread_provisional = false;

    // Example 1: d = [0.42, 0.18] -> mean 0.30, se 0.1768, continue (with mean & se at look 1!)
    let v1 = judge(&make_series_trials(&[0.42, 0.18]), &plan);
    assert_eq!(v1.outcome, Outcome::Continue);
    assert!((v1.mean.unwrap() - 0.30).abs() < 1e-12);
    assert!((v1.se.unwrap() - 0.25 / 2.0_f64.sqrt()).abs() < 1e-12);

    // Example 2: d = [0.42, 0.18, 0.36, 0.28] -> mean 0.31, se 0.125, accepted
    let v2 = judge(&make_series_trials(&[0.42, 0.18, 0.36, 0.28]), &plan);
    assert_eq!(v2.outcome, Outcome::Accepted);
    assert!((v2.mean.unwrap() - 0.31).abs() < 1e-12);
    assert!((v2.se.unwrap() - 0.125).abs() < 1e-12);

    // Example 3: d = [0.10, -0.16] -> mean -0.03, stopped (cannot support closure!)
    let v3 = judge(&make_series_trials(&[0.10, -0.16]), &plan);
    assert_eq!(v3.outcome, Outcome::Stopped);
    assert!(!v3.outcome.may_support_closure());
    assert!((v3.mean.unwrap() - (-0.03)).abs() < 1e-12);

    // Example 4a: 8 jobs, mean = +0.05 -> upper = 0.05 + 0.177 = 0.227 < 0.3 -> level
    let v4a = judge(&make_series_trials(&[0.05; 8]), &plan);
    assert_eq!(v4a.outcome, Outcome::Level);
    assert!(v4a.outcome.may_support_closure());

    // Example 4b: 8 jobs, mean = +0.15 -> upper = 0.15 + 0.177 = 0.327 >= 0.3 -> unresolved
    let v4b = judge(&make_series_trials(&[0.15; 8]), &plan);
    assert_eq!(v4b.outcome, Outcome::Unresolved);
    assert!(!v4b.outcome.may_support_closure());

    // Example 5 (M0-T04): slowed by 1.0 unit -> worse after 2 jobs
    let v5 = judge(&make_series_trials(&[-1.0, -1.0]), &plan);
    assert_eq!(v5.outcome, Outcome::Worse);
    assert!(v5.outcome.may_support_closure());

    // Example 6 (D14 stack): 4 * 0.3 = 1.2 -> accepted at look 1 (2 jobs)
    let v6 = judge(&make_series_trials(&[1.2, 1.2]), &plan);
    assert_eq!(v6.outcome, Outcome::Accepted);
    assert_eq!(v6.jobs.len(), 2);

    // Example 7 (pessimistic 0.36): thresholds +0.509, +0.360, +0.255
    let mut pess = plan.clone();
    pess.job_error = 0.36;
    assert_eq!(
        judge(&make_series_trials(&[0.50, 0.50]), &pess).outcome,
        Outcome::Continue
    );
    assert_eq!(
        judge(&make_series_trials(&[0.52, 0.52]), &pess).outcome,
        Outcome::Accepted
    );
    assert_eq!(
        judge(&make_series_trials(&[0.37; 4]), &pess).outcome,
        Outcome::Accepted
    );
    assert_eq!(
        judge(&make_series_trials(&[0.26; 8]), &pess).outcome,
        Outcome::Accepted
    );
}

#[test]
fn zero_spread_deterministic_rule_and_rider_rule() {
    let mut det = VerdictPlan::default_planned();
    det.job_error = 0.0;

    assert_eq!(
        judge(&make_series_trials(&[0.01, 0.01]), &det).outcome,
        Outcome::Accepted
    );
    assert_eq!(
        judge(&make_series_trials(&[-0.01, -0.01]), &det).outcome,
        Outcome::Worse
    );
    assert_eq!(
        judge(&make_series_trials(&[0.0, 0.0]), &det).outcome,
        Outcome::Level
    );

    // Deterministic + blind_spot -> mean == 0 becomes Rider
    let mut det_rider = det.clone();
    det_rider.blind_spot = Some("toy_blind".to_string());
    assert_eq!(
        judge(&make_series_trials(&[0.0, 0.0]), &det_rider).outcome,
        Outcome::Rider
    );
    assert_eq!(
        judge(&make_series_trials(&[-0.01, -0.01]), &det_rider).outcome,
        Outcome::Worse
    );
    assert_eq!(
        judge(&make_series_trials(&[0.01, 0.01]), &det_rider).outcome,
        Outcome::Accepted
    );

    // General noisy rule + blind_spot (Spec 04 §8.4 & §8.6):
    let mut rider_plan = VerdictPlan::default_planned();
    rider_plan.blind_spot = Some("toy_blind".to_string());
    // Stopped -> Rider
    assert_eq!(
        judge(&make_series_trials(&[0.10, -0.16]), &rider_plan).outcome,
        Outcome::Rider
    );
    // Level -> Rider
    assert_eq!(
        judge(&make_series_trials(&[0.05; 8]), &rider_plan).outcome,
        Outcome::Rider
    );
    // Unresolved -> Rider
    assert_eq!(
        judge(&make_series_trials(&[0.15; 8]), &rider_plan).outcome,
        Outcome::Rider
    );
    // Worse stays Worse!
    assert_eq!(
        judge(&make_series_trials(&[-0.50, -0.50]), &rider_plan).outcome,
        Outcome::Worse
    );
    // Accepted stays Accepted!
    assert_eq!(
        judge(&make_series_trials(&[0.50, 0.50]), &rider_plan).outcome,
        Outcome::Accepted
    );
    // Continue stays Continue!
    assert_eq!(
        judge(&make_series_trials(&[0.30, 0.30]), &rider_plan).outcome,
        Outcome::Continue
    );
}

// ---------------------------------------------------------------------------
// 4. D21 Null Freeze (Spec 04 §8.10)
// ---------------------------------------------------------------------------

#[test]
fn check_null_freeze_thresholds_and_recovery() {
    // < 10 samples never freezes
    let f9 = check_null_freeze(&[1.0; 9], 0.25);
    assert!(!f9.frozen);
    assert_eq!(f9.reason, None);

    // 10 clean samples: |mean| <= 0.158, sd <= 0.375
    let clean = [
        0.05, -0.04, 0.10, -0.08, 0.02, -0.01, 0.09, -0.07, 0.03, -0.05,
    ];
    let f_clean = check_null_freeze(&clean, 0.25);
    assert!(!f_clean.frozen);
    assert_eq!(f_clean.reason, None);
    assert!((f_clean.mean_threshold.unwrap() - 2.0 * 0.25 / 10.0_f64.sqrt()).abs() < 1e-12);
    assert!((f_clean.spread_threshold.unwrap() - 0.375).abs() < 1e-12);

    // Mean drift > 0.158 with small spread -> FreezeReason::Mean
    let mean_drift = [0.20; 10];
    let f_mean = check_null_freeze(&mean_drift, 0.25);
    assert!(f_mean.frozen);
    assert_eq!(f_mean.reason, Some(FreezeReason::Mean));

    // High spread > 0.375 with zero mean -> FreezeReason::Spread
    let spread_bad = [0.5, -0.5, 0.5, -0.5, 0.5, -0.5, 0.5, -0.5, 0.5, -0.5];
    let f_spread = check_null_freeze(&spread_bad, 0.25);
    assert!(f_spread.frozen);
    assert_eq!(f_spread.reason, Some(FreezeReason::Spread));

    // Both mean and spread bad -> FreezeReason::MeanAndSpread
    let both_bad = [0.8, -0.1, 0.9, -0.2, 0.8, -0.1, 0.9, -0.2, 0.8, -0.1];
    let f_both = check_null_freeze(&both_bad, 0.25);
    assert!(f_both.frozen);
    assert_eq!(f_both.reason, Some(FreezeReason::MeanAndSpread));

    // Recovery: bad prefix followed by 10 clean values lifts freeze
    let mut recovered = both_bad.to_vec();
    recovered.extend_from_slice(&clean);
    let f_rec = check_null_freeze(&recovered, 0.25);
    assert!(!f_rec.frozen);
    assert_eq!(f_rec.reason, None);
}

// ---------------------------------------------------------------------------
// 5. High-Precision erf / erfc / normal_cdf Verification
// ---------------------------------------------------------------------------

/// Independent composite Simpson integration of `(2/sqrt(pi)) * integral_0^x exp(-t^2) dt`
/// to cross-check `erf(x)` to < 1e-13.
fn erf_simpson_reference(x: f64) -> f64 {
    let n = 20_000usize; // even
    let h = x / (n as f64);
    let mut sum = 1.0 + (-x * x).exp();
    for i in 1..n {
        let t = (i as f64) * h;
        let coeff = if i % 2 == 0 { 2.0 } else { 4.0 };
        sum += coeff * (-t * t).exp();
    }
    FRAC_2_SQRT_PI * sum * (h / 3.0)
}

#[test]
fn erf_and_normal_cdf_are_accurate_to_1e_13() {
    for &x in &[0.0, 0.1, 0.5, 1.0, 1.5, 2.0, 3.0, 3.49, 3.51, 4.0, 5.0] {
        let got = erf(x);
        let expected = erf_simpson_reference(x);
        assert!(
            (got - expected).abs() < 1e-13,
            "erf({x}): got={got:.16}, expected={expected:.16}"
        );
        assert_eq!(erf(-x), -got);
        assert!(((erfc(x) + erfc(-x)) - 2.0).abs() < 1e-14);
    }

    assert!((normal_cdf(0.0) - 0.5).abs() < 1e-15);
    assert!((normal_cdf(1.959963984540054) - 0.975).abs() < 1e-13);
    assert!((normal_cdf(-1.959963984540054) - 0.025).abs() < 1e-13);
    assert!((normal_cdf(1.2815515655446004) - 0.90).abs() < 1e-13);
}

// ---------------------------------------------------------------------------
// 6. Planning Table Simulation (Spec 04 §8.8 & M0-T03)
// ---------------------------------------------------------------------------

#[test]
fn simulation_reproduces_spec_04_section_8_8_planning_table() {
    // Direct draw (pool_control = false), job_error = 0.25
    let mut cfg25 = SimulationConfig::default_for_error(0.25, false, 42);
    cfg25.candidates_per_gain = 40_000;
    let t25 = simulate_planning_table(&cfg25);

    // Spec 04 §8.8: 0 -> ~5%, 4.3; 0.3 -> ~90%, 4.2; 0.6 -> >99%, 2.2; 1.2 -> 100%, 2.0
    assert!((t25.rows[0].accepted_share - 0.05).abs() < 0.01);
    assert!((t25.rows[0].mean_jobs - 4.3).abs() < 0.15);
    assert!((t25.rows[1].accepted_share - 0.90).abs() < 0.02);
    assert!((t25.rows[1].mean_jobs - 4.2).abs() < 0.15);
    assert!(t25.rows[2].accepted_share > 0.99);
    assert!((t25.rows[2].mean_jobs - 2.2).abs() < 0.15);
    assert!(t25.rows[3].accepted_share > 0.999);
    assert!((t25.rows[3].mean_jobs - 2.0).abs() < 0.05);

    // Direct draw, job_error = 0.36
    let mut cfg36 = SimulationConfig::default_for_error(0.36, false, 43);
    cfg36.candidates_per_gain = 40_000;
    let t36 = simulate_planning_table(&cfg36);

    // Spec 04 §8.8: 0 -> ~5%, 4.3; 0.3 -> ~66%, 5.1; 0.6 -> ~99%, 3.0; 1.2 -> 100%, 2.0
    assert!((t36.rows[0].accepted_share - 0.05).abs() < 0.01);
    assert!((t36.rows[0].mean_jobs - 4.3).abs() < 0.15);
    assert!((t36.rows[1].accepted_share - 0.66).abs() < 0.02);
    assert!((t36.rows[1].mean_jobs - 5.1).abs() < 0.15);
    assert!(t36.rows[2].accepted_share > 0.985);
    assert!((t36.rows[2].mean_jobs - 3.0).abs() < 0.15);
    assert!(t36.rows[3].accepted_share > 0.999);
    assert!((t36.rows[3].mean_jobs - 2.0).abs() < 0.05);

    // Spec 04 §8.3: assumed 0.25 when truth is 0.36 -> false accepts rise to ~15%
    let mut mis = SimulationConfig::default_for_error(0.25, false, 44);
    mis.true_gains = vec![0.0];
    mis.true_job_error = 0.36;
    mis.candidates_per_gain = 20_000;
    let t_mis = simulate_planning_table(&mis);
    assert!((t_mis.rows[0].accepted_share - 0.15).abs() < 0.02);

    let formatted = format_planning_table(&t25);
    assert!(formatted.contains("seed=42"));
    assert!(formatted.contains("direct-draw"));
    assert!(formatted.contains("0.30"));
}

#[test]
fn m0_t03_planted_gains_1000_candidates_within_5pp_of_pooled_simulation() {
    // Run the judge's pooled-control planning simulation (20,000 candidates per gain).
    let mut sim_cfg = SimulationConfig::default_for_error(0.25, true, 1001);
    sim_cfg.candidates_per_gain = 20_000;
    let sim = simulate_planning_table(&sim_cfg);

    // Verify pooled-control matches packs/toy/README.md §7 expectations:
    // 0 -> ~2-3%, 0.3 -> ~94%, 0.6 -> >99%, 1.2 -> >99.9%
    assert!(sim.rows[0].accepted_share < 0.04);
    assert!((sim.rows[1].accepted_share - 0.94).abs() < 0.02);
    assert!(sim.rows[2].accepted_share > 0.99);
    assert!(sim.rows[3].accepted_share > 0.999);

    // Now run 1,000 planted candidates at each of 0, 0.3, 0.6, 1.2 through full D20 4-round
    // TrialInput generation and the pure `judge()` function (M0-T03).
    let run_sd = 0.31_f64;
    let arm_sd = 0.085_f64; // per packs/toy/README.md §5.1 -> sd(copy-base) = 0.25 exactly
    let plan = VerdictPlan {
        looks: vec![2, 4, 8],
        accept_se: 2.0,
        worse_se: 2.0,
        job_error: 0.25,
        job_error_source: JobErrorSource::History,
        null_jobs: 20,
        spread_provisional: false,
        smallest_gain: 0.3,
        blind_spot: None,
        ..VerdictPlan::default_planned()
    };

    let mut rng = SplitMix64::new(2026);
    let gains = [0.0, 0.3, 0.6, 1.2];
    let n_candidates = 1_000usize;

    for (gi, &gain) in gains.iter().enumerate() {
        let mut accepted = 0usize;
        let mut stopped = 0usize;

        for c in 0..n_candidates {
            let mut series_trials = Vec::new();
            let mut final_outcome = Outcome::Unresolved;

            for look_idx in 0..8 {
                let job_id = format!("g{gi}_c{c}_j{look_idx}");
                let base_arm_err = arm_sd * rng.next_normal();
                let copy_arm_err = arm_sd * rng.next_normal();
                let cand_arm_err = arm_sd * rng.next_normal();

                // Lead-in trial
                series_trials.push(TrialInput {
                    job_id: job_id.clone(),
                    index: 0,
                    arm: "a".to_string(),
                    role: ArmRole::Base,
                    score: 1500.0 + base_arm_err + run_sd * rng.next_normal(),
                    lead_in: true,
                    interrupted: false,
                    job_state: JobState::Done,
                    job_fault: None,
                    artifact: None,
                    at: None,
                });

                // 4 palindromic rounds
                let mut idx = 1u32;
                for r in 0..4 {
                    let round_arms: [(&str, ArmRole, f64); 3] = if r % 2 == 0 {
                        [
                            ("a", ArmRole::Base, base_arm_err),
                            ("b", ArmRole::Copy, copy_arm_err),
                            ("c", ArmRole::Candidate, gain + cand_arm_err),
                        ]
                    } else {
                        [
                            ("c", ArmRole::Candidate, gain + cand_arm_err),
                            ("b", ArmRole::Copy, copy_arm_err),
                            ("a", ArmRole::Base, base_arm_err),
                        ]
                    };
                    for &(arm, role, shift) in &round_arms {
                        series_trials.push(TrialInput {
                            job_id: job_id.clone(),
                            index: idx,
                            arm: arm.to_string(),
                            role,
                            score: 1500.0 + shift + run_sd * rng.next_normal(),
                            lead_in: false,
                            interrupted: false,
                            job_state: JobState::Done,
                            job_fault: None,
                            artifact: None,
                            at: None,
                        });
                        idx += 1;
                    }
                }

                let jobs_done = look_idx + 1;
                if matches!(jobs_done, 2 | 4 | 8) {
                    let verdict = judge(&series_trials, &plan);
                    if verdict.outcome.is_terminal() {
                        final_outcome = verdict.outcome;
                        break;
                    }
                }
            }

            if final_outcome == Outcome::Accepted {
                accepted += 1;
            }
            if final_outcome == Outcome::Stopped {
                stopped += 1;
                assert!(!final_outcome.may_support_closure());
            }
        }

        let observed_share = (accepted as f64) / (n_candidates as f64);
        let simulated_share = sim.rows[gi].accepted_share;
        let diff_pp = (observed_share - simulated_share).abs() * 100.0;
        assert!(
            diff_pp <= 5.0,
            "M0-T03 gain={gain}: observed={:.2}%, simulated={:.2}%, diff={:.2}pp > 5pp",
            observed_share * 100.0,
            simulated_share * 100.0,
            diff_pp
        );
        if gain == 0.0 {
            assert!(stopped > 0, "null candidates should sometimes stop early");
        }
    }
}

// ---------------------------------------------------------------------------
// 7. M0-T01 Null Resampling
// ---------------------------------------------------------------------------

#[test]
fn m0_t01_resample_null_test_provisional_and_final() {
    let run_sd = 0.31_f64;
    let arm_sd = 0.085_f64;
    let mut rng = SplitMix64::new(777);

    let mut generate_null_jobs = |count: usize| -> Vec<TrialInput> {
        let mut trials = Vec::new();
        for j in 0..count {
            let job_id = format!("null_{j:03}");
            let a_err = arm_sd * rng.next_normal();
            let b_err = arm_sd * rng.next_normal();
            let c_err = arm_sd * rng.next_normal();
            let mut idx = 1u32;
            for r in 0..4 {
                let round_arms = if r % 2 == 0 {
                    [
                        ("a", ArmRole::Base, a_err),
                        ("b", ArmRole::Copy, b_err),
                        ("c", ArmRole::Candidate, c_err),
                    ]
                } else {
                    [
                        ("c", ArmRole::Candidate, c_err),
                        ("b", ArmRole::Copy, b_err),
                        ("a", ArmRole::Base, a_err),
                    ]
                };
                for &(arm, role, err) in &round_arms {
                    trials.push(TrialInput {
                        job_id: job_id.clone(),
                        index: idx,
                        arm: arm.to_string(),
                        role,
                        score: 1500.0 + err + run_sd * rng.next_normal(),
                        lead_in: false,
                        interrupted: false,
                        job_state: JobState::Done,
                        job_fault: None,
                        artifact: Some("same_hash".to_string()),
                        at: Some(format!("2027-01-10T01:{:02}:00Z", j)),
                    });
                    idx += 1;
                }
            }
        }
        trials
    };

    // 15 null jobs -> provisional (< 20), passes M0-T01 (<= 70/1000 centred accepted)
    let trials15 = generate_null_jobs(15);
    let cfg = NullResampleConfig {
        seed: 12345,
        ..NullResampleConfig::default()
    };
    let r15 = resample_null_test(&trials15, &cfg).expect("15 null jobs");
    assert_eq!(r15.seed, 12345);
    assert_eq!(r15.null_jobs, 15);
    assert!(r15.spread_provisional);
    assert_eq!(r15.job_error_source, JobErrorSource::History);
    assert!(r15.per_round_spread.is_some());
    assert!(r15.expected_per_job_spread.is_some());
    assert!(r15.hidden_job_error.is_some());
    assert!(r15.centred_accepted <= 70);
    assert!(r15.passed);

    let text15 = format_null_resample_report(&r15);
    assert!(text15.contains("seed=12345"));
    assert!(text15.contains("spread provisional"));
    assert!(text15.contains("per-round spread"));
    assert!(text15.contains("hidden per-job error"));

    // Determinism check with same seed
    let r15_again = resample_null_test(&trials15, &cfg).expect("repeat");
    assert_eq!(r15, r15_again);

    // 25 null jobs -> NOT provisional (>= 20)
    let trials25 = generate_null_jobs(25);
    let r25 = resample_null_test(&trials25, &cfg).expect("25 null jobs");
    assert!(!r25.spread_provisional);
    assert!(r25.passed);
    let text25 = format_null_resample_report(&r25);
    assert!(!text25.contains("spread provisional"));
}

// ---------------------------------------------------------------------------
// 8. M0-T10 Identical-Pair Backtest
// ---------------------------------------------------------------------------

#[test]
fn m0_t10_backtest_strict_hash_matching_and_unused_pairs() {
    let mut rng = SplitMix64::new(9001);
    let mut trials = Vec::new();

    // 1) 40 jobs of identical hash "hash_alpha" (2-arm pairs with sd = 0.25)
    for i in 0..40 {
        let job_id = format!("alpha_{i:02}");
        let diff = 0.25 * rng.next_normal();
        for r in 0..4 {
            trials.push(TrialInput {
                job_id: job_id.clone(),
                index: (r * 2 + 1) as u32,
                arm: "a".to_string(),
                role: ArmRole::Base,
                score: 1500.0,
                lead_in: false,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: Some("hash_alpha".to_string()),
                at: Some(format!("2027-01-10T02:{:02}:00Z", i)),
            });
            trials.push(TrialInput {
                job_id: job_id.clone(),
                index: (r * 2 + 2) as u32,
                arm: "b".to_string(),
                role: ArmRole::Copy,
                score: 1500.0 + diff,
                lead_in: false,
                interrupted: false,
                job_state: JobState::Done,
                job_fault: None,
                artifact: Some("hash_alpha".to_string()),
                at: Some(format!("2027-01-10T02:{:02}:00Z", i)),
            });
        }
    }

    // 2) Singleton job for "hash_solo" -> 1 pair, cannot form a 2-job look -> unused!
    for &(arm, role, idx) in &[("a", ArmRole::Base, 1u32), ("b", ArmRole::Copy, 2u32)] {
        trials.push(TrialInput {
            job_id: "solo_01".to_string(),
            index: idx,
            arm: arm.to_string(),
            role,
            score: 1500.0,
            lead_in: false,
            interrupted: false,
            job_state: JobState::Done,
            job_fault: None,
            artifact: Some("hash_solo".to_string()),
            at: Some("2027-01-10T03:00:00Z".to_string()),
        });
    }

    // 3) Job with null artifact hashes -> MUST NOT match even though names/scores match!
    for &(arm, role, idx) in &[("a", ArmRole::Base, 1u32), ("b", ArmRole::Copy, 2u32)] {
        trials.push(TrialInput {
            job_id: "null_art_01".to_string(),
            index: idx,
            arm: arm.to_string(),
            role,
            score: 1500.0,
            lead_in: false,
            interrupted: false,
            job_state: JobState::Done,
            job_fault: None,
            artifact: None,
            at: Some("2027-01-10T03:05:00Z".to_string()),
        });
    }

    // 4) Job with different artifact hashes -> MUST NOT match!
    trials.push(TrialInput {
        job_id: "diff_art_01".to_string(),
        index: 1,
        arm: "a".to_string(),
        role: ArmRole::Base,
        score: 1500.0,
        lead_in: false,
        interrupted: false,
        job_state: JobState::Done,
        job_fault: None,
        artifact: Some("hash_one".to_string()),
        at: Some("2027-01-10T03:10:00Z".to_string()),
    });
    trials.push(TrialInput {
        job_id: "diff_art_01".to_string(),
        index: 2,
        arm: "b".to_string(),
        role: ArmRole::Candidate,
        score: 1505.0,
        lead_in: false,
        interrupted: false,
        job_state: JobState::Done,
        job_fault: None,
        artifact: Some("hash_two".to_string()),
        at: Some("2027-01-10T03:10:00Z".to_string()),
    });

    let plan = VerdictPlan::default_planned();
    let report = backtest_identical_pairs(&trials, &plan);

    // 40 alpha pairs + 1 solo pair = 41 total (null_art and diff_art strictly ignored).
    assert_eq!(report.pairs_total, 41);
    assert_eq!(report.used_pairs + report.unused_pairs, report.pairs_total);
    assert!(report.unused_pairs >= 1);
    assert!(report.series_total >= 5);

    let text = format_backtest_report(&report);
    assert!(text.contains("pairs_total:"));
    assert!(text.contains("unused_pairs:"));
    assert!(text.contains("accepted:"));
    assert!(text.contains("accepted_share:"));
}

// ---------------------------------------------------------------------------
// 9. Calibration Panel & `hx chance` (Spec 04 §13-14, Spec 08 §6.2, M0-09, M0-T05, M0-T11)
// ---------------------------------------------------------------------------

#[test]
fn calibration_reproduces_spec_04_section_13_1_worked_example_and_refuses_invalid() {
    let trees = vec![
        PanelTreeInput {
            tree_id: "A".to_string(),
            series_id: Some("s1".to_string()),
            official_scores: vec![1500.0, 1500.2, 1500.1, 1500.1], // k=4, mean=1500.1
            local_mean: 1501.9,
            local_jobs: 2,
        },
        PanelTreeInput {
            tree_id: "B".to_string(),
            series_id: Some("s2".to_string()),
            official_scores: vec![1500.8, 1501.0, 1500.9], // k=3, mean=1500.9
            local_mean: 1503.1,
            local_jobs: 2,
        },
    ];

    let cal = compute_calibration("main", "eval-1", &trees, 0.55, 0.25).expect("valid panel");
    assert!((cal.offset - 2.0).abs() < 1e-12);
    assert!((cal.offset_sd - 0.08_f64.sqrt()).abs() < 1e-12); // ~0.2828
    assert!((cal.measurement_floor - 0.3456575858659356).abs() < 1e-12); // ~0.35
    assert!((cal.error - 0.42334235554690246).abs() < 1e-12); // spec prints 0.42
    assert!(cal.error > 0.0);

    // Order invariance check (B before A gives identical CalibrationRecord)
    let reversed = vec![trees[1].clone(), trees[0].clone()];
    let cal_rev = compute_calibration("main", "eval-1", &reversed, 0.55, 0.25).unwrap();
    assert_eq!(cal, cal_rev);

    // Refuses < 2 trees
    assert_eq!(
        compute_calibration("main", "eval-1", &trees[..1], 0.55, 0.25),
        Err(CalibrationError::TooFewTrees {
            found: 1,
            required: 2
        })
    );

    // Refuses < 2 official scores on a tree
    let mut bad_off = trees.clone();
    bad_off[0].official_scores = vec![1500.1];
    assert_eq!(
        compute_calibration("main", "eval-1", &bad_off, 0.55, 0.25),
        Err(CalibrationError::TooFewOfficialScores {
            tree_id: "A".to_string(),
            found: 1,
            required: 2
        })
    );

    // Refuses < 2 local jobs on a tree
    let mut bad_loc = trees.clone();
    bad_loc[1].local_jobs = 1;
    assert_eq!(
        compute_calibration("main", "eval-1", &bad_loc, 0.55, 0.25),
        Err(CalibrationError::TooFewLocalJobs {
            tree_id: "B".to_string(),
            found: 1,
            required: 2
        })
    );

    // Prediction interval (Spec 04 §13.2)
    let (lo, hi) = prediction_interval_90(1502.0, 0.42, 0.125, 0.55, 4);
    let expected_sd = (0.42_f64.powi(2) + 0.125_f64.powi(2) + 0.55_f64.powi(2) / 4.0).sqrt();
    assert!((hi - lo - 2.0 * 1.645 * expected_sd).abs() < 1e-12);
}

#[test]
fn chance_reproduces_m0_09_spec_04_and_spec_08_tables() {
    // M0-09 & Spec 04 §14: s_official = 0.55, s_local = 0.0, b = 0.1, k = 1 -> ~80%
    let c_exact = compute_chance(1500.7, 1500.0, 0.0, 0.55, 0.0, 0.0, 0.1, 1);
    assert!(
        (c_exact.chance - 0.80).abs() < 0.015,
        "exact offset +0.7: {}",
        c_exact.chance
    );
    let c_u05 = compute_chance(1500.9, 1500.0, 0.0, 0.55, 0.5, 0.0, 0.1, 1);
    assert!(
        (c_u05.chance - 0.80).abs() < 0.01,
        "offset unc 0.5 +0.9: {}",
        c_u05.chance
    );
    let c_u10 = compute_chance(1501.4, 1500.0, 0.0, 0.55, 1.0, 0.0, 0.1, 1);
    assert!(
        (c_u10.chance - 0.80).abs() < 0.01,
        "offset unc 1.0 +1.4: {}",
        c_u10.chance
    );

    // Spec 04 §14 & Spec 08 §6.1: two exclusive runs, b = 0 -> ~80% at +0.07 (exact) and +0.26 (s_offset=0.5)
    let c_2r_exact = compute_chance(1500.07, 1500.0, 0.0, 0.55, 0.0, 0.0, 0.0, 2);
    assert!(
        (c_2r_exact.chance - 0.80).abs() < 0.01,
        "2-run exact +0.07: {}",
        c_2r_exact.chance
    );
    let c_2r_u05 = compute_chance(1500.26, 1500.0, 0.0, 0.55, 0.5, 0.0, 0.0, 2);
    assert!(
        (c_2r_u05.chance - 0.80).abs() < 0.01,
        "2-run u=0.5 +0.26: {}",
        c_2r_u05.chance
    );
    assert!((c_2r_u05.margin_for_80_pct.unwrap() - 0.26).abs() < 0.01);

    // Spec 04 §14 end-to-end worked example:
    // m = 1502.05, pass_mark = 1501.50 (margin +0.55), s_official = 0.55, s_offset = 0.42, s_local = 0.125, b = 0.1
    let e2e = compute_chance(1502.05, 1501.00, 0.50, 0.55, 0.42, 0.125, 0.1, 1);
    assert!((e2e.chance - 0.70).abs() < 0.01, "e2e: {}", e2e.chance);
    assert!(
        (e2e.margin_for_80_pct.unwrap() - 0.86).abs() < 0.01,
        "e2e margin_for_80: {:?}",
        e2e.margin_for_80_pct
    );

    // Spec 08 §6.2 worked examples table:
    // s_official = 0.55, s_offset = 0.5, s_local = 0.2, b = 0.1
    let table_08_6_2 = [
        (-0.5_f64, 0.23_f64, 0.36_f64),
        (0.0, 0.45, 0.63),
        (0.4, 0.63, 0.81),
        (1.0, 0.81, 0.95),
        (1.5, 0.88, 0.98),
    ];
    for &(margin, exp_1run, exp_2run) in &table_08_6_2 {
        let out = compute_chance(1500.0 + margin, 1495.0, 5.0, 0.55, 0.5, 0.2, 0.1, 2);
        assert!(
            (out.chance_one_run - exp_1run).abs() < 0.01,
            "Spec 08 §6.2 margin={margin}: 1-run got {:.4}, expected {:.2}",
            out.chance_one_run,
            exp_1run
        );
        assert!(
            (out.chance - exp_2run).abs() < 0.01,
            "Spec 08 §6.2 margin={margin}: 2-run got {:.4}, expected {:.2}",
            out.chance,
            exp_2run
        );
    }
}

#[test]
fn evaluate_chance_for_tree_enforces_m0_t05_and_m0_t11() {
    let trees = vec![
        PanelTreeInput {
            tree_id: "o-101".to_string(),
            series_id: Some("s1".to_string()),
            official_scores: vec![1500.0, 1500.4, 1500.2],
            local_mean: 1500.2,
            local_jobs: 2,
        },
        PanelTreeInput {
            tree_id: "o-102".to_string(),
            series_id: Some("s2".to_string()),
            official_scores: vec![1501.0, 1501.4, 1501.2],
            local_mean: 1501.2,
            local_jobs: 2,
        },
    ];
    let cal = compute_calibration("main", "eval-1", &trees, 0.55, 0.25).unwrap();

    let base_req = TreeChanceRequest {
        tree_id: "t-cand-1".to_string(),
        lineage: "main".to_string(),
        marked_ceiling: false,
        has_official_evaluator: true,
        live_bar: Some(LiveBar {
            bar: 1500.0,
            step: 1.0,
        }),
        calibration: Some(cal.clone()),
        predicted_mean: 1502.0,
        s_official: 0.55,
        s_local: 0.125,
        bad_draw_rate: 0.1,
        exclusive_runs: 1,
    };

    // Valid calibrated tree succeeds with chance in (0, 1)
    let ok = evaluate_chance_for_tree(&base_req).expect("valid tree chance");
    assert!(ok.chance.chance > 0.0 && ok.chance.chance < 1.0);
    assert_eq!(ok.chance.pass_mark, 1501.0);
    assert!((ok.chance.margin - 1.0).abs() < 1e-12);

    // M0-T05: marked_ceiling refused
    let mut ceiling_req = base_req.clone();
    ceiling_req.marked_ceiling = true;
    let err = evaluate_chance_for_tree(&ceiling_req).unwrap_err();
    assert_eq!(err.reason_code(), "marked_ceiling");
    assert!(matches!(err, ChanceRefusal::MarkedCeiling { .. }));

    // M0-T11: uncalibrated lineage refused
    let mut uncal_req = base_req.clone();
    uncal_req.lineage = "new".to_string();
    uncal_req.calibration = None;
    let err = evaluate_chance_for_tree(&uncal_req).unwrap_err();
    assert_eq!(err.reason_code(), "uncalibrated_lineage");

    // Lineage mismatch also refused as uncalibrated_lineage
    let mut mismatch_req = base_req.clone();
    mismatch_req.lineage = "alt".to_string();
    let err = evaluate_chance_for_tree(&mismatch_req).unwrap_err();
    assert_eq!(err.reason_code(), "uncalibrated_lineage");

    // Live bar unavailable refused (never uses stored bar)
    let mut no_bar = base_req.clone();
    no_bar.live_bar = None;
    let err = evaluate_chance_for_tree(&no_bar).unwrap_err();
    assert_eq!(err.reason_code(), "live_bar_unavailable");

    // Pack without official evaluator refused
    let mut no_eval = base_req.clone();
    no_eval.has_official_evaluator = false;
    let err = evaluate_chance_for_tree(&no_eval).unwrap_err();
    assert_eq!(err.reason_code(), "no_official_evaluator");
}
