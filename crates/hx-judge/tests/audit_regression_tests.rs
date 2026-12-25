//! Targeted regression tests for Wave 1 audit findings in `crates/hx-judge` (#1, #14, #20).

use hx_judge::{
    backtest_identical_pairs, binomial_p_value_ge, check_null_freeze, compute_chance,
    compute_job_error, evaluate_j09_agreement, exact_sample_sd, fit_relation_with_min_points,
    judge, resample_null_diffs, ArmRole, J09Status, JobErrorSource, JobState, NullResampleConfig,
    Outcome, PairChoice, RelationPoint, RelationState, TrialInput, TripwireSpec, VerdictPlan,
};

fn make_job_trials(job_id: &str, base: f64, copy: f64, cand: f64) -> Vec<TrialInput> {
    vec![
        TrialInput {
            job_id: job_id.to_string(),
            index: 1,
            arm: "a".to_string(),
            role: ArmRole::Base,
            score: base,
            lead_in: false,
            interrupted: false,
            job_state: JobState::Done,
            job_fault: None,
            artifact: Some("hash_ctrl".to_string()),
            at: Some("2026-01-01T00:00:00Z".to_string()),
        },
        TrialInput {
            job_id: job_id.to_string(),
            index: 2,
            arm: "b".to_string(),
            role: ArmRole::Copy,
            score: copy,
            lead_in: false,
            interrupted: false,
            job_state: JobState::Done,
            job_fault: None,
            artifact: Some("hash_ctrl".to_string()),
            at: Some("2026-01-01T00:00:00Z".to_string()),
        },
        TrialInput {
            job_id: job_id.to_string(),
            index: 3,
            arm: "c".to_string(),
            role: ArmRole::Candidate,
            score: cand,
            lead_in: false,
            interrupted: false,
            job_state: JobState::Done,
            job_fault: None,
            artifact: Some("hash_cand".to_string()),
            at: Some("2026-01-01T00:00:00Z".to_string()),
        },
    ]
}

// ---------------------------------------------------------------------------
// Finding #1: NaN / Inf / overflow fail-closed in exact_sample_sd, judge, check_null_freeze
// ---------------------------------------------------------------------------

#[test]
fn finding_1_exact_sample_sd_and_compute_job_error_reject_non_finite_and_overflow() {
    assert_eq!(exact_sample_sd(&[0.0, f64::NAN]), None);
    assert_eq!(exact_sample_sd(&[0.0, f64::INFINITY]), None);
    assert_eq!(exact_sample_sd(&[0.0, f64::NEG_INFINITY]), None);
    assert_eq!(exact_sample_sd(&[1e200, -1e200]), None);

    // 10 null diffs containing NaN must NOT collapse job_error to 0.0.
    let mut nulls = vec![0.1; 10];
    nulls[5] = f64::NAN;
    let est = compute_job_error(&nulls, 0.25);
    assert_eq!(est.source, JobErrorSource::Planned);
    assert!((est.job_error - 0.25).abs() < 1e-12);
}

#[test]
fn finding_1_judge_rejects_invalid_plan_parameters_without_zero_spread_accept() {
    let mut trials = Vec::new();
    trials.extend(make_job_trials("j1", 10.0, 10.0, 10.001));
    trials.extend(make_job_trials("j2", 10.0, 10.0, 10.001));

    for bad_plan in [
        VerdictPlan {
            job_error: f64::NAN,
            ..VerdictPlan::default_planned()
        },
        VerdictPlan {
            job_error: -0.5,
            ..VerdictPlan::default_planned()
        },
        VerdictPlan {
            job_error: f64::INFINITY,
            ..VerdictPlan::default_planned()
        },
        VerdictPlan {
            accept_se: f64::NAN,
            ..VerdictPlan::default_planned()
        },
        VerdictPlan {
            accept_se: -1.0,
            ..VerdictPlan::default_planned()
        },
        VerdictPlan {
            worse_se: f64::NAN,
            ..VerdictPlan::default_planned()
        },
        VerdictPlan {
            worse_se: -2.0,
            ..VerdictPlan::default_planned()
        },
    ] {
        let v = judge(&trials, &bad_plan);
        assert_eq!(v.outcome, Outcome::Unresolved);
        assert_eq!(v.mean, None);
        assert_eq!(v.se, None);
    }
}

#[test]
fn finding_1_check_null_freeze_fails_closed_on_non_finite_and_overflow() {
    // Non-finite null diffs (window >= 10)
    let mut nulls = vec![0.01; 10];
    nulls[3] = f64::NAN;
    assert!(check_null_freeze(&nulls, 0.25).frozen);

    // Non-finite null diffs (window < 10)
    assert!(check_null_freeze(&[0.0, f64::NAN], 0.25).frozen);

    // Non-finite or negative planned_job_error
    let clean = vec![0.01; 10];
    assert!(check_null_freeze(&clean, f64::NAN).frozen);
    assert!(check_null_freeze(&clean, f64::INFINITY).frozen);
    assert!(check_null_freeze(&clean, -0.1).frozen);

    // Huge-magnitude overflow in sample variance
    let huge = vec![
        1e200, -1e200, 1e200, -1e200, 1e200, -1e200, 1e200, -1e200, 1e200, -1e200,
    ];
    assert!(check_null_freeze(&huge, 0.25).frozen);
}

// ---------------------------------------------------------------------------
// Finding #14: Tripwires, relation permutation invariance, calibration math, backtest
// ---------------------------------------------------------------------------

#[test]
fn finding_14_deterministic_empty_tripwire_blocks_accept_and_never_emits_level() {
    let mut trials = Vec::new();
    // Final look (n = 2 with looks = [2]): mean = 0.05, se = 0.01 / sqrt(2) ~ 0.00707.
    // mean >= 2.0 * se (would Accept), AND mean + 2.0 * se = 0.064 < smallest_gain = 1.0!
    // Must return Unresolved, NEVER Accepted and NEVER closure-supporting Level!
    trials.extend(make_job_trials("j1", 10.0, 10.0, 10.05));
    trials.extend(make_job_trials("j2", 10.0, 10.0, 10.05));

    let plan = VerdictPlan {
        looks: vec![2],
        accept_se: 2.0,
        worse_se: 2.0,
        job_error: 0.01,
        smallest_gain: 1.0,
        tripwires: vec![TripwireSpec {
            id: "det_empty".to_string(),
            max_loss: 0.1,
            reference: 1.0,
            noisy: false,
            null_error: 0.0,
            threshold_se: 2.0,
            lower_is_worse: true,
            observed: vec![], // empty deterministic wire!
        }],
        ..VerdictPlan::default_planned()
    };

    let v = judge(&trials, &plan);
    assert_eq!(v.outcome, Outcome::Unresolved);
    assert!(!v.outcome.may_support_closure());

    // Noisy tripwire with NaN or negative null_error must trip fail-closed (`Worse`).
    for bad_null_error in [f64::NAN, f64::INFINITY, -0.5] {
        let mut bad_plan = plan.clone();
        bad_plan.tripwires = vec![TripwireSpec {
            id: "noisy_bad".to_string(),
            max_loss: 0.5,
            reference: 1.0,
            noisy: true,
            null_error: bad_null_error,
            threshold_se: 2.0,
            lower_is_worse: true,
            observed: vec![1.0, 1.0],
        }];
        let v_bad = judge(&trials, &bad_plan);
        assert_eq!(v_bad.outcome, Outcome::Worse);
        assert_eq!(v_bad.tripwire.as_deref(), Some("noisy_bad"));
    }
}

#[test]
fn finding_14_relation_explicit_predictions_are_permutation_invariant() {
    let mut pts: Vec<RelationPoint> = (0..22)
        .map(|i| {
            let x = i as f64;
            let y = 2.0 * x + 1.0;
            // Make the last 2 chronological points miss their explicit predictions.
            let (py, hw) = if i >= 20 { (y + 10.0, 0.5) } else { (y, 1.0) };
            RelationPoint {
                x,
                y,
                timestamp_s: (i as i64) * 3600,
                judge_version: 1,
                predicted_y: Some(py),
                predicted_half_width: Some(hw),
            }
        })
        .collect();

    let fit_chron = fit_relation_with_min_points(&pts, 20, 0, 100_000, 1);
    assert_eq!(fit_chron.state, RelationState::Stale);
    assert_eq!(fit_chron.recent_misses, 2);

    // Reverse input order — must produce identical state and recent_misses.
    pts.reverse();
    let fit_rev = fit_relation_with_min_points(&pts, 20, 0, 100_000, 1);
    assert_eq!(fit_rev.state, fit_chron.state);
    assert_eq!(fit_rev.recent_misses, fit_chron.recent_misses);
}

#[test]
fn finding_14_calibration_handles_large_k_large_spreads_and_sharp_quadrature() {
    // 1. k > i32::MAX must not wrap negative.
    let huge_k = (i32::MAX as usize) + 10;
    let out_k = compute_chance(10.0, 9.0, 0.5, 0.5, 0.5, 0.2, 0.05, huge_k);
    assert!(out_k.chance.is_finite() && (0.0..=1.0).contains(&out_k.chance));
    assert!(out_k.chance >= out_k.chance_one_run);

    // 2. Huge spreads (> 1e154) must not overflow to NaN.
    let out_big = compute_chance(1e200, 0.0, 0.0, 1e200, 1e200, 1e200, 0.0, 2);
    assert!(out_big.combined_spread.is_finite());
    assert!(out_big.chance.is_finite());
    assert!(out_big.margin_for_80_pct.is_some_and(f64::is_finite));

    // 3. Sharp transition: s_official = 1e-4 << s_shared = 1.0, margin = 0, b = 0, k = 2.
    // Analytical expectation is 0.5 + O(1e-4); specifically:
    // E_u[1 - (1 - Phi(u / 1e-4))^2] = 0.5 + (1e-4 / sqrt(2*pi)) * integral_{-inf}^{inf} (Phi(t) - Phi(t)^2) dt
    // where integral (Phi(t) - Phi(t)^2) dt = 1 / sqrt(pi) ~ 0.56419,
    // so excess over 0.5 is ~ 1e-4 / (pi * sqrt(2)) ~ 2.2508e-5 -> ~0.50002251.
    let sharp = compute_chance(0.0, 0.0, 0.0, 1e-4, 1.0, 0.0, 0.0, 2);
    let expected = 0.5 + 1e-4 / (std::f64::consts::PI * std::f64::consts::SQRT_2);
    assert!(
        (sharp.chance - expected).abs() < 1e-6,
        "sharp quadrature error too high: got {}, expected {}",
        sharp.chance,
        expected
    );
}

#[test]
fn finding_14_backtest_excludes_jobs_with_nan_or_trace_and_resample_rejects_nan() {
    // Job j1 has a non-finite score on a 3rd arm -> entire job must be excluded.
    let mut j1 = make_job_trials("j1", 10.0, 10.0, f64::NAN);
    // Job j2 has a Trace trial -> entire job must be excluded.
    let mut j2 = make_job_trials("j2", 10.0, 10.0, 10.0);
    j2.push(TrialInput {
        job_id: "j2".to_string(),
        index: 4,
        arm: "trace".to_string(),
        role: ArmRole::Trace,
        score: 9.0,
        lead_in: false,
        interrupted: false,
        job_state: JobState::Done,
        job_fault: None,
        artifact: Some("hash_trace".to_string()),
        at: Some("2026-01-01T00:00:00Z".to_string()),
    });
    // Job j3 is completely clean -> yields 1 identical pair (`hash_ctrl`).
    let j3 = make_job_trials("j3", 10.0, 10.1, 10.2);

    let mut all = Vec::new();
    all.append(&mut j1);
    all.append(&mut j2);
    all.extend(j3);

    let report = backtest_identical_pairs(&all, &VerdictPlan::default_planned());
    assert_eq!(
        report.pairs_total, 1,
        "j1 (NaN) and j2 (Trace) must both be excluded"
    );

    // resample_null_diffs rejects NaN / Inf
    let cfg = NullResampleConfig::default();
    assert!(resample_null_diffs(&[0.1, f64::NAN, 0.2], &cfg).is_err());
    assert!(resample_null_diffs(&[0.1, f64::INFINITY, 0.2], &cfg).is_err());
}

// ---------------------------------------------------------------------------
// Finding #20: O(n) binomial_p_value_ge and slice-length check in evaluate_j09_agreement
// ---------------------------------------------------------------------------

#[test]
fn finding_20_binomial_large_n_and_j09_length_mismatch() {
    // O(n) binomial at n = 10_000 should complete in milliseconds with accurate p-value.
    let p = binomial_p_value_ge(5_000, 10_000, 0.5);
    assert!((p - 0.503_989).abs() < 1e-4, "unexpected p={p}");

    // Mismatched slice lengths must fail closed instead of silently truncating.
    let owner = vec![PairChoice::A; 35];
    let judge_short = vec![PairChoice::A; 30];
    let rep = evaluate_j09_agreement(&owner, &judge_short, &[0.5], None, 0.70);
    assert_eq!(rep.status, J09Status::Fail);
    assert!(
        rep.reasons
            .iter()
            .any(|r| r.contains("mismatched slice lengths")),
        "expected mismatch reason, got {:?}",
        rep.reasons
    );
}
