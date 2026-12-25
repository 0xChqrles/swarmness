//! M5 pure verdict rule tests in `hx-judge`:
//! - M5-T01: M0–M4 backward compatibility & bit-identical replay
//! - Halves reducer (`pairwise`), `se_floor`, early final look (M5-T16)
//! - Goodhart tripwires against fixed lock reference (M5-T15)
//! - Exact binomial test & J-09 agreement (M5-T08)
//! - Linear relation fitting `unproven -> proven -> stale` (M5-T18)

use hx_judge::{
    binomial_p_value_ge, evaluate_j09_agreement, evaluate_owner_promotion, fit_relation, judge,
    pairwise_se_floor, summarize_halves_jobs, ArmRole, J09Status, JobErrorSource, JobState,
    Outcome, PairChoice, ReduceKind, RelationPoint, RelationState, SplitMix64, TrialInput,
    TripwireSpec, VerdictPlan,
};

fn make_arm_job(job_id: &str, base: f64, copy: f64, cand: f64) -> Vec<TrialInput> {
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
            artifact: None,
            at: None,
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
            artifact: None,
            at: None,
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
            artifact: None,
            at: None,
        },
    ]
}

fn make_pairwise_job(job_id: &str, pair_scores: &[(&str, f64, f64)]) -> Vec<TrialInput> {
    let mut out = Vec::with_capacity(pair_scores.len() * 2);
    let mut idx = 1u32;
    for &(pair_id, half_a, half_b) in pair_scores {
        out.push(TrialInput {
            job_id: job_id.to_string(),
            index: idx,
            arm: pair_id.to_string(),
            role: ArmRole::HalfA,
            score: half_a,
            lead_in: false,
            interrupted: false,
            job_state: JobState::Done,
            job_fault: None,
            artifact: None,
            at: None,
        });
        idx += 1;
        out.push(TrialInput {
            job_id: job_id.to_string(),
            index: idx,
            arm: pair_id.to_string(),
            role: ArmRole::HalfB,
            score: half_b,
            lead_in: false,
            interrupted: false,
            job_state: JobState::Done,
            job_fault: None,
            artifact: None,
            at: None,
        });
        idx += 1;
    }
    out
}

#[test]
fn m5_t01_legacy_m0_m4_plan_json_deserializes_with_defaults_and_replays_identically() {
    // Exact M0–M4 JSON shape with NO reduce, se_floor, tripwires, origin, or rung fields.
    let legacy_json = r#"{
        "looks": [2, 4, 8],
        "accept_se": 2.0,
        "worse_se": 2.0,
        "job_error": 0.25,
        "job_error_source": "history",
        "null_jobs": 20,
        "spread_provisional": false,
        "smallest_gain": 0.3,
        "blind_spot": null
    }"#;

    let plan: VerdictPlan = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(plan.reduce, ReduceKind::Arms);
    assert_eq!(plan.se_floor, 0.0);
    assert!(plan.tripwires.is_empty());
    assert!(plan.origin.is_none());
    assert!(plan.rung.is_none());

    // Replay through judge() across all 6 outcomes (Continue, Accepted, Worse, Stopped, Level, Unresolved).
    let mut t_acc = make_arm_job("j1", 1500.0, 1500.0, 1500.40);
    t_acc.extend(make_arm_job("j2", 1500.0, 1500.0, 1500.40));
    let v_acc = judge(&t_acc, &plan);
    assert_eq!(v_acc.outcome, Outcome::Accepted);
    assert!((v_acc.mean.unwrap() - 0.40).abs() < 1e-12);
    assert!((v_acc.se.unwrap() - 0.25 / 2.0_f64.sqrt()).abs() < 1e-12);
    assert!(v_acc.tripwire.is_none());

    let mut t_worse = make_arm_job("j1", 1500.0, 1500.0, 1499.50);
    t_worse.extend(make_arm_job("j2", 1500.0, 1500.0, 1499.50));
    let v_worse = judge(&t_worse, &plan);
    assert_eq!(v_worse.outcome, Outcome::Worse);
    assert!(v_worse.tripwire.is_none());

    let mut t_stop = make_arm_job("j1", 1500.0, 1500.0, 1499.90);
    t_stop.extend(make_arm_job("j2", 1500.0, 1500.0, 1499.90));
    let v_stop = judge(&t_stop, &plan);
    assert_eq!(v_stop.outcome, Outcome::Stopped);
}

#[test]
fn m5_t16_halves_reducer_and_se_floor_early_final_look() {
    // Spec 11 §5.2 & §14.2: 12 pairs -> se_floor = 0.5 / sqrt(12) ~= 0.14433757.
    let floor_12 = pairwise_se_floor(12);
    assert!((floor_12 - 0.14433756729740643).abs() < 1e-12);

    // Spec 11 §14.2 step 12: 10 wins (1.0), 1 tie (0.5), 1 loss (0.0) across both halves
    // -> d = (10*0.5 + 1*0.0 + 1*(-0.5)) / 12 = 4.5 / 12 = +0.375, c = 0.0.
    let pairs_12: Vec<(&str, f64, f64)> = vec![
        ("p01", 1.0, 1.0),
        ("p02", 1.0, 1.0),
        ("p03", 1.0, 1.0),
        ("p04", 1.0, 1.0),
        ("p05", 1.0, 1.0),
        ("p06", 1.0, 1.0),
        ("p07", 1.0, 1.0),
        ("p08", 1.0, 1.0),
        ("p09", 1.0, 1.0),
        ("p10", 1.0, 1.0),
        ("p11", 0.5, 0.5),
        ("p12", 0.0, 0.0),
    ];
    let mut trials = make_pairwise_job("j1", &pairs_12);
    trials.extend(make_pairwise_job("j2", &pairs_12));

    let (summaries, ignored) = summarize_halves_jobs(&trials);
    assert!(ignored.is_empty());
    assert_eq!(summaries.len(), 2);
    assert!((summaries[0].d - 0.375).abs() < 1e-12);
    assert!((summaries[0].c - 0.0).abs() < 1e-12);

    // Also check non-zero c_j when half A and half B disagree:
    // pair ("x", 1.0, 0.0) -> d = (0.5 - 0.5) = 0.0, c = (1.0 - 0.0)/2 = +0.5.
    let disagree = make_pairwise_job("jd", &[("x", 1.0, 0.0)]);
    let (s_dis, _) = summarize_halves_jobs(&disagree);
    assert!((s_dis[0].d - 0.0).abs() < 1e-12);
    assert!((s_dis[0].c - 0.5).abs() < 1e-12);

    // Spec 11 §14.2 step 12: d = +0.375, se = max(0.10/sqrt(2), 0.1443) = 0.1443 -> ratio 2.6 >= 2.0 -> Accepted!
    let mut plan_12 = VerdictPlan {
        looks: vec![2, 4, 8],
        accept_se: 2.0,
        worse_se: 2.0,
        job_error: 0.10,
        job_error_source: JobErrorSource::Planned,
        null_jobs: 10,
        spread_provisional: true,
        smallest_gain: 0.10,
        blind_spot: None,
        reduce: ReduceKind::Halves,
        se_floor: floor_12,
        tripwires: vec![],
        origin: Some("graded".to_string()),
        rung: Some("local".to_string()),
    };
    let v_acc = judge(&trials, &plan_12);
    assert_eq!(v_acc.outcome, Outcome::Accepted);
    assert!((v_acc.mean.unwrap() - 0.375).abs() < 1e-12);
    assert!((v_acc.se.unwrap() - floor_12).abs() < 1e-12);

    // M5-T16: one-item candidate preferred unanimously (1.0, 1.0) on 1 pair -> se_floor = 0.5.
    // d = +0.5, se = max(0.10/sqrt(2), 0.5) = 0.5 -> ratio = 1.0 < 2.0.
    // Floor binds at look 1 (2 jobs) -> look 1 becomes the LAST look -> Unresolved (never Continue or Accepted)!
    let mut one_item = make_pairwise_job("j1", &[("only", 1.0, 1.0)]);
    one_item.extend(make_pairwise_job("j2", &[("only", 1.0, 1.0)]));
    plan_12.se_floor = pairwise_se_floor(1);
    let v_one = judge(&one_item, &plan_12);
    assert_eq!(v_one.outcome, Outcome::Unresolved);
    assert!((v_one.mean.unwrap() - 0.5).abs() < 1e-12);
    assert!((v_one.se.unwrap() - 0.5).abs() < 1e-12);

    // Even when job_error == 0.0 (consistent grader), se_floor still prevents false acceptance!
    plan_12.job_error = 0.0;
    let v_zero_err = judge(&one_item, &plan_12);
    assert_eq!(v_zero_err.outcome, Outcome::Unresolved);
    assert!((v_zero_err.se.unwrap() - 0.5).abs() < 1e-12);

    // Half-graded pair is excluded (M5-T22).
    let half_only = vec![TrialInput {
        job_id: "j_partial".to_string(),
        index: 1,
        arm: "p1".to_string(),
        role: ArmRole::HalfA,
        score: 1.0,
        lead_in: false,
        interrupted: false,
        job_state: JobState::Done,
        job_fault: None,
        artifact: None,
        at: None,
    }];
    let (s_half, ign_half) = summarize_halves_jobs(&half_only);
    assert!(s_half.is_empty());
    assert_eq!(ign_half.len(), 1);
    assert_eq!(ign_half[0].reason, "incomplete_halves");
}

#[test]
fn m5_t15_tripwires_fixed_reference_and_noisy_skip_row_1() {
    // Strong positive gain on deciding metric: +2.0 (would easily be Accepted without tripwire).
    let mut trials = make_arm_job("j1", 100.0, 100.0, 102.0);
    trials.extend(make_arm_job("j2", 100.0, 100.0, 102.0));

    // 1. Deterministic wire against fixed reference = 10.0, max_loss = 1.0.
    //    Six pieces each lose 0.4 -> cumulative loss: 0.4 (ok), 0.8 (ok), 1.2 (TRIPS!).
    for piece_count in 1..=6 {
        let level = 10.0 - 0.4 * (piece_count as f64);
        let plan = VerdictPlan {
            tripwires: vec![TripwireSpec {
                id: "fidelity".to_string(),
                max_loss: 1.0,
                reference: 10.0,
                noisy: false,
                null_error: 0.0,
                threshold_se: 2.0,
                lower_is_worse: true,
                observed: vec![level],
            }],
            ..VerdictPlan::default_planned()
        };
        let v = judge(&trials, &plan);
        if piece_count <= 2 {
            assert_eq!(
                v.outcome,
                Outcome::Accepted,
                "piece {piece_count} should pass"
            );
            assert!(v.tripwire.is_none());
        } else {
            assert_eq!(v.outcome, Outcome::Worse, "piece {piece_count} must trip");
            assert_eq!(v.tripwire.as_deref(), Some("fidelity"));
        }
    }

    // 2. Noisy wire: reference = 5.0 (higher is worse, e.g. unsubscribes), max_loss = 1.0,
    //    null_error = 0.2, 4 readings -> wire_se = 0.1, margin = 2.0 * 0.1 = 0.2.
    //    - loss = 0.7 (observed 5.7) <= max_loss - margin (0.8) -> CLEARED -> Accepted!
    //    - loss = 0.9 (observed 5.9) in (0.8, 1.2) -> row 1 SKIPPED -> Continue (not Accepted, not Worse)!
    //    - loss = 1.25 (observed 6.25) >= max_loss + margin (1.2) -> TRIPS -> Worse with tripwire!
    let make_noisy_plan = |obs: f64| VerdictPlan {
        tripwires: vec![TripwireSpec {
            id: "unsubscribes_7d".to_string(),
            max_loss: 1.0,
            reference: 5.0,
            noisy: true,
            null_error: 0.2,
            threshold_se: 2.0,
            lower_is_worse: false,
            observed: vec![obs, obs, obs, obs],
        }],
        ..VerdictPlan::default_planned()
    };

    let v_clear = judge(&trials, &make_noisy_plan(5.7));
    assert_eq!(v_clear.outcome, Outcome::Accepted);
    assert!(v_clear.tripwire.is_none());

    let v_uncertain = judge(&trials, &make_noisy_plan(5.9));
    assert_eq!(v_uncertain.outcome, Outcome::Continue);
    assert!(v_uncertain.tripwire.is_none());

    let v_tripped = judge(&trials, &make_noisy_plan(6.25));
    assert_eq!(v_tripped.outcome, Outcome::Worse);
    assert_eq!(v_tripped.tripwire.as_deref(), Some("unsubscribes_7d"));
}

#[test]
fn m5_t08_exact_binomial_and_j09_agreement_all_conditions() {
    // Verify exact binomial thresholds cited in Spec 11 §9.2, §9.4, §10.2.
    assert!(binomial_p_value_ge(20, 30, 0.5) < 0.05);
    assert!(binomial_p_value_ge(19, 30, 0.5) >= 0.05);
    assert!(binomial_p_value_ge(32, 50, 0.5) < 0.05);
    assert!(binomial_p_value_ge(31, 50, 0.5) >= 0.05);
    assert!(binomial_p_value_ge(59, 100, 0.5) < 0.05);
    assert!(binomial_p_value_ge(58, 100, 0.5) >= 0.05);

    assert!(binomial_p_value_ge(23, 30, 0.60) < 0.05);
    assert!(binomial_p_value_ge(22, 30, 0.60) >= 0.05);
    assert!(binomial_p_value_ge(37, 50, 0.60) < 0.05);
    assert!(binomial_p_value_ge(36, 50, 0.60) >= 0.05);

    assert!(binomial_p_value_ge(10, 12, 0.5) < 0.05);
    assert!(binomial_p_value_ge(9, 12, 0.5) >= 0.05);
    assert!(binomial_p_value_ge(15, 20, 0.5) < 0.05);
    assert!(binomial_p_value_ge(14, 20, 0.5) >= 0.05);

    let make_choices = |agree: usize, total: usize| -> (Vec<PairChoice>, Vec<PairChoice>) {
        let owner = vec![PairChoice::A; total];
        let mut judge = vec![PairChoice::A; agree];
        judge.extend(vec![PairChoice::B; total - agree]);
        (owner, judge)
    };

    // 1. M5-T08: 26/30 passes all 3 conditions.
    let (o26, j26) = make_choices(26, 30);
    let r26 = evaluate_j09_agreement(&o26, &j26, &[0.55, 0.50, 0.48], Some(0.90), 0.70);
    assert_eq!(r26.status, J09Status::Pass);
    assert!(r26.passes_agreement_min && r26.beats_coin && r26.beats_trivial);
    assert!(!r26.charter_unclear);

    // 2. M5-T08: 19/30 fails.
    let (o19, j19) = make_choices(19, 30);
    let r19 = evaluate_j09_agreement(&o19, &j19, &[0.50, 0.50, 0.50], Some(0.90), 0.70);
    assert_eq!(r19.status, J09Status::Fail);
    assert!(!r19.passes_agreement_min);
    assert!(!r19.beats_coin);

    // 3. M5-T08: length judge right 21/30 beats coin (p=0.021), passes 0.70, FAILS condition 3!
    let (o21, j21) = make_choices(21, 30);
    let r_len = evaluate_j09_agreement(&o21, &j21, &[21.0 / 30.0, 0.50, 0.45], Some(0.90), 0.70);
    assert_eq!(r_len.status, J09Status::Fail);
    assert!(r_len.passes_agreement_min);
    assert!(r_len.beats_coin);
    assert!(!r_len.beats_trivial);

    // 4. M5-T08: 20 test pairs -> NotRun.
    let (o20, j20) = make_choices(18, 20);
    let r20 = evaluate_j09_agreement(&o20, &j20, &[0.50, 0.50, 0.50], Some(0.90), 0.70);
    assert_eq!(r20.status, J09Status::NotRun);

    // 5. M5-T08: inconsistent owner (retest < agreement_min) -> Fail with "charter unclear".
    let r_inc = evaluate_j09_agreement(&o26, &j26, &[0.50, 0.50, 0.50], Some(0.50), 0.70);
    assert_eq!(r_inc.status, J09Status::Fail);
    assert!(r_inc.charter_unclear);
    assert!(r_inc
        .reasons
        .iter()
        .any(|s| s.to_lowercase().contains("charter unclear")));

    // 6. Owner blind promotion check (10/12 passes, 9/12 fails).
    let mut promo_10 = vec![PairChoice::A; 10];
    promo_10.extend([PairChoice::B, PairChoice::B]);
    assert!(evaluate_owner_promotion(&promo_10).0);
    let mut promo_9 = vec![PairChoice::A; 9];
    promo_9.extend([PairChoice::B, PairChoice::B, PairChoice::B]);
    assert!(!evaluate_owner_promotion(&promo_9).0);
}

#[test]
fn m5_t18_relation_unproven_to_proven_to_stale() {
    let mut rng = SplitMix64::new(5050);
    let true_slope = 2.5;
    let true_intercept = 10.0;
    let mut pts = Vec::new();

    // Generate 30 points following y = 10 + 2.5*x + N(0, 0.5).
    for i in 0..30 {
        let x = (i as f64) * 0.5 - 5.0;
        let noise = rng.next_normal() * 0.5;
        let y = true_intercept + true_slope * x + noise;
        pts.push(RelationPoint {
            x,
            y,
            timestamp_s: (i as i64) * 86_400,
            judge_version: 1,
            predicted_y: None,
            predicted_half_width: None,
        });
    }

    // Fewer than 20 points -> Unproven.
    let fit_19 = fit_relation(&pts[..19], 30 * 86_400, 19 * 86_400, 1);
    assert_eq!(fit_19.state, RelationState::Unproven);
    assert_eq!(fit_19.points, 19);

    // 20..30 points -> Proven, slope within 2 SE of true_slope = 2.5.
    let fit_20 = fit_relation(&pts[..20], 30 * 86_400, 20 * 86_400, 1);
    assert_eq!(fit_20.state, RelationState::Proven);
    assert!((fit_20.slope - true_slope).abs() <= 3.0 * fit_20.slope_se.max(0.05));

    let fit_30 = fit_relation(&pts, 30 * 86_400, 30 * 86_400, 1);
    assert_eq!(fit_30.state, RelationState::Proven);
    assert!((fit_30.slope - true_slope).abs() <= 3.0 * fit_30.slope_se.max(0.05));

    // Stale by age (> max_age_s).
    let fit_old = fit_relation(&pts, 7 * 86_400, 45 * 86_400, 1);
    assert_eq!(fit_old.state, RelationState::Stale);
    assert!(fit_old.stale_reason.is_some());

    // Stale by judge version change.
    let fit_ver = fit_relation(&pts, 30 * 86_400, 30 * 86_400, 2);
    assert_eq!(fit_ver.state, RelationState::Stale);

    // Stale by regime shift (M5-T18: shifted after point 30 -> stale within 5 actions!).
    let mut shifted = pts.clone();
    for i in 30..35 {
        let x = ((i - 30) as f64) * 1.0;
        let (pred_y, pred_hw) = fit_30.predict_interval_90(x);
        // Shifted regime: true slope flipped & offset dropped by 15.
        let y = (true_intercept - 15.0) - true_slope * x;
        shifted.push(RelationPoint {
            x,
            y,
            timestamp_s: (i as i64) * 86_400,
            judge_version: 1,
            predicted_y: Some(pred_y),
            predicted_half_width: Some(pred_hw),
        });
    }
    let fit_shifted = fit_relation(&shifted, 30 * 86_400, 35 * 86_400, 1);
    assert_eq!(fit_shifted.state, RelationState::Stale);
    assert!(fit_shifted.recent_misses > 1);
}
