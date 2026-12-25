//! Tests for M1-07 (failure classes & waits) and M1-08 (quota sampling & D32 pacing),
//! covering M1-T01a..d, M1-T01h..l, M1-T03c, Claude half-usage cutoff, early-leg cap,
//! outside-use detection, weekly cost per point, and start checks 1..9.

use chrono::{Duration, TimeZone, Utc};
use tempfile::TempDir;

use hx_adapters::{
    claude_half_usage_cutoff_utc, evaluate_window_pace, evaluate_window_pace_with_share,
    is_sample_plannable, reserve_from_share_pct, slot_headroom_score, Clearance, Clock,
    CloseReason, EndClass, PreflightOutcome, PreflightRefusalReason, ProviderState, QuestionAction,
    QuotaPacer, QuotaPacerConfig, QuotaProbeRow, StartCheckInput, StartRefusal, TestClock,
    TokenCounts, WindowSample, DEFAULT_BURST_B, DEFAULT_RESERVE_Q,
};
use hx_core::Ledger;

fn week_sample(
    provider: &str,
    used: f64,
    opened_at: chrono::DateTime<Utc>,
    observed_at: chrono::DateTime<Utc>,
) -> QuotaProbeRow {
    QuotaProbeRow {
        provider: provider.to_string(),
        window: "week".to_string(),
        used_fraction: Some(used),
        resets_at: Some(opened_at + Duration::days(7)),
        window_duration_secs: Some(7 * 86_400),
        source: "status line".to_string(),
        observed_at,
    }
}

fn ok_start_input(provider: &str, now: chrono::DateTime<Utc>) -> StartCheckInput {
    StartCheckInput {
        provider: provider.to_string(),
        kind: "build".to_string(),
        stop_file_present: false,
        paused_or_draining: false,
        lease_expires_at: Some(now + Duration::hours(12)),
        preflight: PreflightOutcome::ok(provider, "2.1.358", Clearance::Private, now),
        brief_class: Clearance::Private,
        vendor_clearance: Clearance::Private,
        active_provider_sessions_with_subagents: 0,
        active_fleet_legs: 0,
        fleet_ceiling: 1,
        disk_above_watermark: false,
    }
}

#[test]
fn m1_t03c_d32_pacing_formula_exact_boundary_and_worked_examples() {
    let opened = Utc.with_ymd_and_hms(2027, 1, 10, 0, 0, 0).unwrap();
    let resets = opened + Duration::days(7); // 168 hours

    // Verify all worked examples from `07-quota.md` §3.1 (q = 0.2, b = 0.05):
    let table = [
        (0.00_f64, 0.05_f64),
        (0.10, 0.13),
        (0.30, 0.29),
        (0.50, 0.45),
        (0.90, 0.77),
    ];
    for (elapsed_frac, expected_limit) in table {
        let secs = (elapsed_frac * 7.0 * 86_400.0).round() as i64;
        let t = opened + Duration::seconds(secs);
        let sample = WindowSample::from_probe_row(&week_sample("claude", 0.0, opened, t), None);
        let res = evaluate_window_pace(&sample, t, DEFAULT_RESERVE_Q, DEFAULT_BURST_B).unwrap();
        assert!(
            (res.allowed_limit - expected_limit).abs() < 1e-6,
            "at elapsed={elapsed_frac}, expected limit {expected_limit}, got {}",
            res.allowed_limit
        );
    }
    // Approaching reset (1 second before reset) approaches 85%, whereas at/after reset
    // (`now >= resets_at`) the expired sample is rejected cleanly (`None`).
    let just_before_reset = resets - Duration::seconds(1);
    let sample_near_reset =
        WindowSample::from_probe_row(&week_sample("claude", 0.0, opened, just_before_reset), None);
    let near_res = evaluate_window_pace(
        &sample_near_reset,
        just_before_reset,
        DEFAULT_RESERVE_Q,
        DEFAULT_BURST_B,
    )
    .unwrap();
    assert!((near_res.allowed_limit - 0.85).abs() < 1e-4);
    let sample_at_reset =
        WindowSample::from_probe_row(&week_sample("claude", 0.0, opened, resets), None);
    assert!(
        evaluate_window_pace(&sample_at_reset, resets, DEFAULT_RESERVE_Q, DEFAULT_BURST_B)
            .is_none(),
        "expired sample at now == resets_at must be rejected"
    );

    // M1-T03c exact check: 30% of 7-day window elapsed -> limit is 29%.
    let t_30pct = opened + Duration::seconds((0.30_f64 * 7.0 * 86_400.0).round() as i64);
    let mut pacer = QuotaPacer::new(QuotaPacerConfig::default());
    pacer.register_provider("claude", vec!["week".into()], 4);

    // 60% used -> REFUSED (`over_pace:week`), wake at 68.75% of 168h = 115.5h after open!
    let sample_60 = week_sample("claude", 0.60, opened, t_30pct);
    pacer.record_sample(&sample_60, None, false);
    let err = pacer
        .check_can_start(&ok_start_input("claude", t_30pct), t_30pct)
        .unwrap_err();
    assert_eq!(err, StartRefusal::OverPace("week".into()));
    assert_eq!(err.reason_code(), "over_pace:week");

    let expected_wake = opened + Duration::seconds((0.6875_f64 * 7.0 * 86_400.0).round() as i64);
    match &pacer.provider("claude").unwrap().state {
        ProviderState::Paced { until, window } => {
            assert_eq!(window, "week");
            assert!((*until - expected_wake).num_seconds().abs() <= 1);
            assert!(*until < resets);
        }
        other => panic!("expected Paced state, got {other:?}"),
    }

    // Repair condition to 28% used at 30% elapsed (28% <= 29%) -> ALLOWED!
    let mut pacer2 = QuotaPacer::new(QuotaPacerConfig::default());
    pacer2.register_provider("claude", vec!["week".into()], 4);
    let sample_28 = week_sample("claude", 0.28, opened, t_30pct);
    pacer2.record_sample(&sample_28, None, false);
    assert!(pacer2
        .check_can_start(&ok_start_input("claude", t_30pct), t_30pct)
        .is_ok());
}

#[test]
fn multi_window_pacing_fails_when_any_window_over_pace() {
    // Example 3 of `07-quota.md` §3.1: weekly on pace, five-hour at 40% elapsed with 50% used (limit 37%).
    let week_open = Utc.with_ymd_and_hms(2027, 1, 10, 0, 0, 0).unwrap();
    let fh_open = Utc.with_ymd_and_hms(2027, 1, 12, 10, 0, 0).unwrap();
    let now = fh_open + Duration::hours(2); // 40% of 5h gone

    let mut pacer = QuotaPacer::new(QuotaPacerConfig::default());
    pacer.register_provider("agy", vec!["week".into(), "five_hour".into()], 2);

    pacer.record_sample(&week_sample("agy", 0.20, week_open, now), None, false);
    pacer.record_sample(
        &QuotaProbeRow {
            provider: "agy".into(),
            window: "five_hour".into(),
            used_fraction: Some(0.50),
            resets_at: Some(fh_open + Duration::hours(5)),
            window_duration_secs: Some(5 * 3600),
            source: "agy usage --json".into(),
            observed_at: now,
        },
        None,
        false,
    );

    let err = pacer.check_pace("agy", now).unwrap_err();
    assert_eq!(err, StartRefusal::OverPace("five_hour".into()));

    // Wake is at 56.25% of 5h = 2h 48m 45s after fh_open (~49 minutes after `now`).
    let expected_wake = fh_open + Duration::seconds((0.5625_f64 * 5.0 * 3600.0).ceil() as i64);
    match &pacer.provider("agy").unwrap().state {
        ProviderState::Paced { until, window } => {
            assert_eq!(window, "five_hour");
            assert!((*until - expected_wake).num_seconds().abs() <= 1);
        }
        other => panic!("expected Paced on five_hour, got {other:?}"),
    }

    // Unopened window (`used = 0.0`, `resets_at = None`) constrains nothing (`07-quota.md` §3 rule 5).
    let unopened = WindowSample {
        provider: "claude".into(),
        window: "five_hour".into(),
        used: Some(0.0),
        resets_at: None,
        opened_at: None,
        source: "status line".into(),
        leg: None,
        usable_for_planning: true,
        observed_at: now,
    };
    let res = evaluate_window_pace(&unopened, now, DEFAULT_RESERVE_Q, DEFAULT_BURST_B).unwrap();
    assert!(res.allowed);
}

#[test]
fn claude_half_usage_cutoff_plannable_false_before_2027_01_04_utc() {
    let cutoff = claude_half_usage_cutoff_utc();
    assert_eq!(cutoff, Utc.with_ymd_and_hms(2027, 1, 4, 0, 0, 0).unwrap());

    let before = cutoff - Duration::seconds(1); // 2027-01-03T15:59:59-08:00
    let at_cutoff = cutoff; // 2027-01-03T16:00:00-08:00

    assert!(!is_sample_plannable("claude", before));
    assert!(is_sample_plannable("claude", at_cutoff));
    // Other providers are always plannable.
    assert!(is_sample_plannable("codex", before));
    assert!(is_sample_plannable("agy", before));

    let mut pacer = QuotaPacer::new(QuotaPacerConfig::default());
    pacer.register_provider("claude", vec!["week".into()], 4);

    let (sample_before, _) = pacer.record_sample(
        &week_sample("claude", 0.10, before - Duration::days(2), before),
        None,
        false,
    );
    assert!(!sample_before.usable_for_planning);
    assert_eq!(
        sample_before.to_event_data()["usable_for_planning"],
        serde_json::json!(false)
    );

    // Pre-cutoff legs do NOT count towards the first-10-leg counter or cost-per-point!
    let eval_pre = pacer.record_leg_quota_usage(
        "claude",
        "build",
        "l0",
        "week",
        0.10,
        0.11,
        TokenCounts {
            input: Some(50_000),
            output: Some(5_000),
            ..Default::default()
        },
        before,
    );
    assert!(!eval_pre.usable_for_planning);
    assert!(eval_pre.early_leg_cap_applied);
    assert!(!eval_pre.over_early_cap);
    assert_eq!(pacer.plannable_leg_count("claude", "build"), 0);
    assert!(pacer
        .cost_per_point("claude", "week", before - Duration::days(7))
        .is_none());

    // Post-cutoff leg IS plannable and enters planning derivations.
    let eval_post = pacer.record_leg_quota_usage(
        "claude",
        "build",
        "l1",
        "week",
        0.11,
        0.12,
        TokenCounts {
            input: Some(40_000),
            cached_input: Some(200_000),
            output: Some(8_000),
            ..Default::default()
        },
        at_cutoff,
    );
    assert!(eval_post.usable_for_planning);
    assert_eq!(pacer.plannable_leg_count("claude", "build"), 1);

    let cpp = pacer
        .cost_per_point("claude", "week", before - Duration::days(7))
        .unwrap();
    assert_eq!(cpp.leg_count, 1);
    assert!((cpp.total_points - 1.0).abs() < 1e-6);
    assert!((cpp.input_per_point - 40_000.0).abs() < 1e-3);
    assert!((cpp.cached_input_per_point - 200_000.0).abs() < 1e-3);
    assert!((cpp.output_per_point - 8_000.0).abs() < 1e-3);
}

#[test]
fn early_leg_cap_outside_use_and_jump_alert() {
    let clock = TestClock::from_rfc3339("2027-01-10T10:00:00Z").unwrap();
    let opened = Utc.with_ymd_and_hms(2027, 1, 9, 0, 0, 0).unwrap();

    let mut pacer = QuotaPacer::new(QuotaPacerConfig::default());
    pacer.register_provider("claude", vec!["week".into()], 4);

    // Outside-use detection (Example 4 of `07-quota.md` §3.1: 20% -> 26% with no leg in between = 6 points).
    pacer.record_sample(
        &week_sample("claude", 0.20, opened, clock.now()),
        Some("l1".into()),
        false,
    );
    clock.advance_hours(2);
    let (_, outside) = pacer.record_sample(
        &week_sample("claude", 0.26, opened, clock.now()),
        None,
        true,
    );
    let outside = outside.expect("must detect 6 points of outside use");
    assert!((outside.points - 6.0).abs() < 1e-6);
    assert_eq!(pacer.outside_uses().len(), 1);

    // Mid-leg cap check during first 10 legs: 2.5 points > 2.0 cap -> true.
    assert!(pacer.exceeds_early_leg_cap_mid_leg("claude", "build", 0.26, 0.285));
    assert!(!pacer.exceeds_early_leg_cap_mid_leg("claude", "build", 0.26, 0.275));

    // Leg exceeding 2.0 points during first 10 legs raises alert and holds kind `build`.
    let over = pacer.record_leg_quota_usage(
        "claude",
        "build",
        "l-big",
        "week",
        0.26,
        0.295, // 3.5 points > 2.0 cap
        TokenCounts::default(),
        clock.now(),
    );
    assert!(over.over_early_cap);
    assert_eq!(over.alert.as_ref().unwrap().code, "early_leg_cap_exceeded");
    // Starting another `build` leg is refused until owner clears the hold.
    pacer.record_sample(
        &week_sample("claude", 0.295, opened, clock.now()),
        None,
        false,
    );
    let err = pacer
        .check_can_start(&ok_start_input("claude", clock.now()), clock.now())
        .unwrap_err();
    assert_eq!(err.reason_code(), "provider:cap_hold:build");

    // Owner reviews and clears the hold.
    pacer.clear_kind_hold("claude", "build");

    // Complete 9 more modest plannable legs (total 10 plannable legs of `build`).
    for i in 0..9 {
        clock.advance_mins(10);
        let eval = pacer.record_leg_quota_usage(
            "claude",
            "build",
            &format!("l-mod-{i}"),
            "week",
            0.30,
            0.305, // 0.5 points each
            TokenCounts::default(),
            clock.now(),
        );
        assert!(!eval.over_early_cap);
    }
    assert_eq!(pacer.plannable_leg_count("claude", "build"), 10);

    // 11th leg: early-leg cap is OFF, but > 3x median (median = 0.5, 3x = 1.5; leg uses 2.2) triggers jump alert!
    clock.advance_mins(10);
    let leg11 = pacer.record_leg_quota_usage(
        "claude",
        "build",
        "l-11",
        "week",
        0.31,
        0.332, // 2.2 points
        TokenCounts::default(),
        clock.now(),
    );
    assert!(!leg11.early_leg_cap_applied);
    assert!(!leg11.over_early_cap);
    assert!(leg11.jump_alert);
    assert_eq!(leg11.alert.as_ref().unwrap().code, "quota_jump_detected");
}

#[test]
fn failure_class_state_machine_all_transitions_with_test_clock() {
    let seed = 0xCAFE_1234;
    eprintln!("failure_class_state_machine seed={seed:#x}");

    let clock = TestClock::from_rfc3339("2027-01-10T02:10:00Z").unwrap();
    let mut pacer = QuotaPacer::new(QuotaPacerConfig {
        jitter_seed: seed,
        ..QuotaPacerConfig::default()
    });
    pacer.register_provider("claude", vec!["week".into()], 4);
    pacer.provider_mut("claude").unwrap().session_limit = 4;

    // 1. M1-T01a: QUOTA(Some(resets_at)) -> Closed until resets_at + deterministic jitter (1..5m).
    let resets_at = Utc.with_ymd_and_hms(2027, 1, 10, 9, 0, 0).unwrap();
    let act_a = pacer.handle_end_class(
        "claude",
        &EndClass::Quota(Some(resets_at)),
        None,
        clock.now(),
    );
    assert!(act_a.state_changed);
    assert!(act_a.never_resend_immediately);
    assert!(!act_a.counts_as_question_failure);
    assert_eq!(act_a.question_action, QuestionAction::MoveOrWait);
    // Sole provider waiting -> emits `all_providers_waiting` alert!
    assert_eq!(act_a.alert.as_ref().unwrap().code, "all_providers_waiting");
    let until_a = match act_a.provider_state {
        ProviderState::Closed {
            until,
            reason: CloseReason::Quota,
        } => until,
        other => panic!("expected Closed(Quota), got {other:?}"),
    };
    let jitter_secs = (until_a - resets_at).num_seconds();
    assert!(
        (60..=300).contains(&jitter_secs),
        "jitter must be 1..5 minutes, got {jitter_secs}s"
    );
    assert_eq!(pacer.earliest_wake_if_all_waiting(), Some(until_a));

    // Before `until_a`: try_wake keeps provider closed.
    clock.set(resets_at);
    let still_closed = pacer
        .try_wake(
            "claude",
            &[week_sample("claude", 0.0, resets_at, clock.now())],
            clock.now(),
        )
        .unwrap();
    assert!(matches!(still_closed, ProviderState::Closed { .. }));

    // After `until_a`: try_wake probes fresh 0% sample -> Open!
    clock.set(until_a);
    let woke = pacer
        .try_wake(
            "claude",
            &[week_sample("claude", 0.0, resets_at, clock.now())],
            clock.now(),
        )
        .unwrap();
    assert_eq!(woke, ProviderState::Open);

    // 2. M1-T01b: QUOTA(None) -> 30m -> 60m -> 120m + persistent alert at 3rd wait!
    let t0 = clock.now();
    let q1 = pacer.handle_end_class("claude", &EndClass::Quota(None), Some(&[]), t0);
    assert_eq!(q1.provider_state.until(), Some(t0 + Duration::minutes(30)));

    clock.advance_mins(30);
    let t1 = clock.now();
    let q2 = pacer.handle_end_class("claude", &EndClass::Quota(None), Some(&[]), t1);
    assert_eq!(q2.provider_state.until(), Some(t1 + Duration::minutes(60)));

    clock.advance_mins(60);
    let t2 = clock.now();
    let q3 = pacer.handle_end_class("claude", &EndClass::Quota(None), Some(&[]), t2);
    assert_eq!(q3.provider_state.until(), Some(t2 + Duration::minutes(120)));
    assert_eq!(q3.alert.as_ref().unwrap().code, "quota_unknown_persistent");

    // Reopen after 120m wait with fresh probe.
    clock.advance_mins(120);
    pacer.try_wake(
        "claude",
        &[week_sample("claude", 0.02, resets_at, clock.now())],
        clock.now(),
    );
    assert_eq!(pacer.provider("claude").unwrap().state, ProviderState::Open);

    // 3. M1-T01c: THROTTLE -> backoff 10m -> 20m -> 40m -> 80m, session limit halves (4 -> 2 -> 1 -> 1)!
    let th1_t = clock.now();
    let th1 = pacer.handle_end_class("claude", &EndClass::Throttle, None, th1_t);
    assert!(th1.never_resend_immediately);
    assert_eq!(th1.session_limit, 2);
    assert_eq!(
        th1.provider_state.until(),
        Some(th1_t + Duration::minutes(10))
    );

    clock.advance_mins(10);
    let th2 = pacer.handle_end_class("claude", &EndClass::Throttle, None, clock.now());
    assert_eq!(th2.session_limit, 1);
    assert_eq!(
        th2.provider_state.until(),
        Some(clock.now() + Duration::minutes(20))
    );

    clock.advance_mins(20);
    let th3 = pacer.handle_end_class("claude", &EndClass::Throttle, None, clock.now());
    assert_eq!(
        th3.session_limit, 1,
        "session limit must never drop below 1"
    );
    assert_eq!(
        th3.provider_state.until(),
        Some(clock.now() + Duration::minutes(40))
    );
    assert_eq!(th3.alert.as_ref().unwrap().code, "throttle_persistent");

    // 24 hours without throttle -> session limit recovers +1 (1 -> 2).
    clock.advance_hours(25);
    assert_eq!(
        pacer.maybe_recover_session_limit("claude", clock.now()),
        Some(2)
    );

    // Inline 3 throttle events within 10 minutes also triggers throttle burst!
    pacer.provider_mut("claude").unwrap().state = ProviderState::Open;
    assert!(pacer
        .record_throttle_limit_event("claude", clock.now())
        .is_none());
    clock.advance_mins(2);
    assert!(pacer
        .record_throttle_limit_event("claude", clock.now())
        .is_none());
    clock.advance_mins(2);
    let burst = pacer
        .record_throttle_limit_event("claude", clock.now())
        .expect("3 throttle events in 10 min must trigger burst");
    assert!(matches!(
        burst.provider_state,
        ProviderState::Closed {
            reason: CloseReason::Throttle,
            ..
        }
    ));

    // 4. M1-T01d: CONTEXT -> provider unchanged, FreshSmallerBrief.
    pacer.provider_mut("claude").unwrap().state = ProviderState::Open;
    let ctx_act = pacer.handle_end_class("claude", &EndClass::Context, None, clock.now());
    assert_eq!(ctx_act.provider_state, ProviderState::Open);
    assert!(!ctx_act.state_changed);
    assert_eq!(ctx_act.question_action, QuestionAction::FreshSmallerBrief);
    assert!(!ctx_act.counts_as_question_failure);

    // 5. M1-T01h: REFUSED -> BlockForOwner, never resend, alert!
    let ref_act = pacer.handle_end_class("claude", &EndClass::Refused, None, clock.now());
    assert_eq!(ref_act.question_action, QuestionAction::BlockForOwner);
    assert!(ref_act.never_resend_immediately);
    assert_eq!(ref_act.alert.as_ref().unwrap().code, "model_refused");

    // 6. M1-T01j: DENIED -> Quarantined + alert until doctor passes.
    let den_act = pacer.handle_end_class("claude", &EndClass::Denied, None, clock.now());
    assert!(matches!(
        den_act.provider_state,
        ProviderState::Quarantined { .. }
    ));
    assert_eq!(den_act.alert.as_ref().unwrap().code, "adapter_quarantined");

    // Clear quarantine after doctor + fresh probe -> Open.
    let cleared = pacer
        .clear_after_doctor_and_probe(
            "claude",
            &[week_sample(
                "claude",
                0.01,
                clock.now() - Duration::hours(1),
                clock.now(),
            )],
            clock.now(),
        )
        .unwrap();
    assert_eq!(cleared, ProviderState::Open);

    // 7. M1-T01i: AUTH -> Disabled + alert!
    let auth_act = pacer.handle_end_class("claude", &EndClass::Auth, None, clock.now());
    assert!(matches!(
        auth_act.provider_state,
        ProviderState::Disabled { .. }
    ));
    assert_eq!(auth_act.alert.as_ref().unwrap().code, "auth_lost");
    assert!(auth_act.never_resend_immediately);
}

#[test]
fn start_checks_1_to_9_order_and_ledger_event_compatibility() {
    let clock = TestClock::from_rfc3339("2027-01-12T00:00:00Z").unwrap();
    let opened = Utc.with_ymd_and_hms(2027, 1, 10, 0, 0, 0).unwrap();
    let now = clock.now();

    let mut pacer = QuotaPacer::new(QuotaPacerConfig::default());
    pacer.register_provider("claude", vec!["week".into()], 4);
    let sample = week_sample("claude", 0.15, opened, now);
    let (ws, _) = pacer.record_sample(&sample, None, false);

    // Check 1: STOP file.
    let mut inp = ok_start_input("claude", now);
    inp.stop_file_present = true;
    assert_eq!(pacer.check_can_start(&inp, now), Err(StartRefusal::Stop));

    // Check 1b: Paused / draining.
    inp.stop_file_present = false;
    inp.paused_or_draining = true;
    assert_eq!(pacer.check_can_start(&inp, now), Err(StartRefusal::Paused));

    // Check 2: No / expired lease.
    inp.paused_or_draining = false;
    inp.lease_expires_at = Some(now - Duration::seconds(1));
    assert_eq!(pacer.check_can_start(&inp, now), Err(StartRefusal::NoLease));

    // Check 3: Preflight refused.
    inp.lease_expires_at = Some(now + Duration::hours(6));
    inp.preflight = PreflightOutcome::refused(
        "claude",
        PreflightRefusalReason::ApiKeyPresent,
        Some("ANTHROPIC_API_KEY".into()),
        now,
    );
    assert_eq!(
        pacer.check_can_start(&inp, now).unwrap_err().reason_code(),
        "preflight:api_key_present"
    );

    // Check 5: Brief class exceeds vendor clearance.
    inp.preflight = PreflightOutcome::ok("claude", "2.1.358", Clearance::Open, now);
    inp.brief_class = Clearance::Private;
    inp.vendor_clearance = Clearance::Open;
    assert_eq!(pacer.check_can_start(&inp, now), Err(StartRefusal::Class));

    // Check 6: Stale quota sample (> 15m old) -> QuotaUnknown.
    inp.vendor_clearance = Clearance::Private;
    assert_eq!(
        pacer.check_can_start(&inp, now + Duration::minutes(20)),
        Err(StartRefusal::QuotaUnknown)
    );

    // Check 8: Sessions at limit.
    inp.active_provider_sessions_with_subagents = 1;
    assert_eq!(
        pacer.check_can_start(&inp, now),
        Err(StartRefusal::Sessions)
    );

    // Check 9: Disk above watermark.
    inp.active_provider_sessions_with_subagents = 0;
    inp.disk_above_watermark = true;
    assert_eq!(pacer.check_can_start(&inp, now), Err(StartRefusal::Disk));

    // All 9 checks passing!
    inp.disk_above_watermark = false;
    assert!(pacer.check_can_start(&inp, now).is_ok());

    // Verify `quota.sampled` and `provider.changed` event payloads append cleanly to `hx-core::Ledger`!
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    ledger
        .append("quota.sampled", "runner", ws.to_event_data())
        .unwrap();
    let act = pacer.handle_end_class(
        "claude",
        &EndClass::Quota(Some(opened + Duration::days(7))),
        None,
        now,
    );
    ledger
        .append("provider.changed", "runner", act.provider_event.unwrap())
        .unwrap();
    let report = ledger.rebuild().unwrap();
    assert!(report.events_replayed >= 2);
}

#[test]
fn test_clock_runs_90m_hang_and_backoffs_in_milliseconds() {
    let wall_start = std::time::Instant::now();
    let clock = TestClock::from_rfc3339("2027-01-10T00:00:00Z").unwrap();

    // 90-minute leg ceiling + 30m + 60m + 120m backoff waits via Clock::sleep.
    clock.sleep(std::time::Duration::from_secs(90 * 60));
    clock.sleep(std::time::Duration::from_secs(30 * 60));
    clock.sleep(std::time::Duration::from_secs(60 * 60));
    clock.sleep(std::time::Duration::from_secs(120 * 60));

    assert_eq!(clock.total_slept(), Duration::minutes(300));
    assert_eq!(
        clock.now(),
        Utc.with_ymd_and_hms(2027, 1, 10, 5, 0, 0).unwrap()
    );
    assert!(
        wall_start.elapsed() < std::time::Duration::from_millis(500),
        "virtual clock sleeps must execute in milliseconds"
    );
}

#[test]
fn quota_pacer_try_wake_preserves_alerts_avoids_spin_loops_and_keeps_last_leg_ended_at() {
    let clock = TestClock::from_rfc3339("2027-01-10T10:00:00Z").unwrap();
    let mut pacer = QuotaPacer::new(QuotaPacerConfig::default());
    pacer.register_provider("claude", vec!["week".into()], 4);
    pacer.register_provider("codex", vec!["week".into()], 2);

    // 1. Leg ends on unknown quota at t0 -> 30m wait.
    let t0 = clock.now();
    let first = pacer.handle_end_class("claude", &EndClass::Quota(None), Some(&[]), t0);
    assert_eq!(
        first.provider_state.until(),
        Some(t0 + Duration::minutes(30))
    );
    assert_eq!(
        pacer.provider("claude").unwrap().last_leg_ended_at,
        Some(t0)
    );

    // 2nd wait via `try_wake_with_outcome` (empty probe) -> 60m wait, no persistent alert yet,
    // and `last_leg_ended_at` MUST remain `t0` (not clobbered by wake probe!).
    clock.advance_mins(30);
    let t1 = clock.now();
    let w2 = pacer.try_wake_with_outcome("claude", &[], t1).unwrap();
    assert_eq!(w2.state.until(), Some(t1 + Duration::minutes(60)));
    assert!(w2.alert.is_none());
    assert_eq!(
        pacer.provider("claude").unwrap().last_leg_ended_at,
        Some(t0)
    );

    // 3rd wait via `try_wake_with_outcome` -> 120m wait AND emits `quota_unknown_persistent` alert!
    clock.advance_mins(60);
    let t2 = clock.now();
    let w3 = pacer.try_wake_with_outcome("claude", &[], t2).unwrap();
    assert_eq!(w3.state.until(), Some(t2 + Duration::minutes(120)));
    assert_eq!(
        w3.alert.as_ref().map(|a| a.code.as_str()),
        Some("quota_unknown_persistent"),
        "3rd unknown-quota wait via try_wake must NOT drop quota_unknown_persistent alert"
    );
    assert_eq!(
        pacer.provider("claude").unwrap().last_leg_ended_at,
        Some(t0)
    );

    // 2. Stale `resets_at` (`resets_at + jitter <= now`) on `still_exhausted` wake MUST clamp
    //    `until >= now + backoff` (no hot probe spin loop!).
    clock.advance_mins(120);
    let t3 = clock.now();
    let stale_reset = t3 - Duration::hours(1);
    let stale_exhausted = QuotaProbeRow {
        provider: "claude".to_string(),
        window: "week".to_string(),
        used_fraction: Some(1.0),
        resets_at: Some(stale_reset),
        window_duration_secs: Some(7 * 86_400),
        source: "status line".to_string(),
        observed_at: t3,
    };
    let w_stale = pacer
        .try_wake_with_outcome("claude", &[stale_exhausted], t3)
        .unwrap();
    let until_stale = w_stale.state.until().expect("must remain closed");
    assert!(
        until_stale >= t3 + Duration::minutes(30),
        "stale resets_at + jitter <= now must back off >= 30m, got {until_stale}"
    );

    // 3. `try_wake_with_outcome` when `check_pace` returns `QuotaUnknown` (e.g. expired sample
    //    `resets_at <= now` with used < 0.995) MUST re-close with `until >= now + backoff` instead
    //    of restoring an expired `until <= now`!
    let t4 = until_stale;
    clock.set(t4);
    let expired_non_exhausted = QuotaProbeRow {
        provider: "claude".to_string(),
        window: "week".to_string(),
        used_fraction: Some(0.10),
        resets_at: Some(t4 - Duration::seconds(5)),
        window_duration_secs: Some(7 * 86_400),
        source: "status line".to_string(),
        observed_at: t4,
    };
    let w_exp = pacer
        .try_wake_with_outcome("claude", &[expired_non_exhausted], t4)
        .unwrap();
    let until_exp = w_exp
        .state
        .until()
        .expect("must re-close on expired sample");
    assert!(
        until_exp >= t4 + Duration::minutes(30),
        "QuotaUnknown in try_wake must advance until >= now + backoff, got {until_exp}"
    );
}

#[test]
fn evaluate_window_pace_rejects_expired_non_finite_and_overflow_inputs() {
    let opened = Utc.with_ymd_and_hms(2027, 1, 10, 0, 0, 0).unwrap();
    let resets = opened + Duration::days(7);

    // Expired sample (`now > resets_at`) -> None.
    let expired_row = week_sample("claude", 0.50, opened, resets + Duration::minutes(5));
    let expired_ws = WindowSample::from_probe_row(&expired_row, None);
    assert!(evaluate_window_pace(
        &expired_ws,
        resets + Duration::minutes(5),
        DEFAULT_RESERVE_Q,
        DEFAULT_BURST_B
    )
    .is_none());

    // Non-finite or negative `used`, `q`, `b` -> None.
    let mid = opened + Duration::days(2);
    for bad_used in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01] {
        let ws = WindowSample::from_probe_row(&week_sample("claude", bad_used, opened, mid), None);
        assert!(
            evaluate_window_pace(&ws, mid, DEFAULT_RESERVE_Q, DEFAULT_BURST_B).is_none(),
            "used={bad_used} must return None"
        );
    }
    let ok_ws = WindowSample::from_probe_row(&week_sample("claude", 0.10, opened, mid), None);
    assert!(evaluate_window_pace(&ok_ws, mid, f64::NAN, DEFAULT_BURST_B).is_none());
    assert!(evaluate_window_pace(&ok_ws, mid, DEFAULT_RESERVE_Q, f64::INFINITY).is_none());

    // Overflowing or negative `window_duration_secs` in `WindowSample::from_probe_row` must not panic.
    let huge_dur_row = QuotaProbeRow {
        provider: "codex".to_string(),
        window: "week".to_string(),
        used_fraction: Some(0.10),
        resets_at: Some(resets),
        window_duration_secs: Some(i64::MAX),
        source: "probe".to_string(),
        observed_at: mid,
    };
    let ws_huge = WindowSample::from_probe_row(&huge_dur_row, None);
    assert_eq!(ws_huge.opened_at, Some(opened));

    let neg_dur_row = QuotaProbeRow {
        window_duration_secs: Some(-3600),
        ..huge_dur_row
    };
    let ws_neg = WindowSample::from_probe_row(&neg_dur_row, None);
    assert_eq!(ws_neg.opened_at, Some(opened));

    // Overflowing relative duration strings must return None without panicking.
    assert!(hx_adapters::parse_relative_duration("999999999999999999d").is_none());
    assert!(hx_adapters::parse_relative_duration("9223372036854775807s").is_none());
}

#[test]
fn session_limit_recovery_day_0_guard_throttle_isolation_and_backward_clock() {
    let clock = TestClock::from_rfc3339("2027-01-10T00:00:00Z").unwrap();
    let mut pacer = QuotaPacer::new(QuotaPacerConfig::default());
    pacer.register_provider("claude", vec!["week".into()], 4);

    // Day-0 check: starts at 1, MUST NOT jump 1 -> 2 before a 24h clean window!
    assert_eq!(
        pacer.maybe_recover_session_limit("claude", clock.now()),
        Some(1)
    );
    assert!(pacer.provider("claude").unwrap().last_throttle_at.is_none());

    // 23 hours later: still 1.
    clock.advance_hours(23);
    assert_eq!(
        pacer.maybe_recover_session_limit("claude", clock.now()),
        Some(1)
    );

    // 24 hours total clean window: recovers 1 -> 2 WITHOUT setting `last_throttle_at`!
    clock.advance_hours(1);
    assert_eq!(
        pacer.maybe_recover_session_limit("claude", clock.now()),
        Some(2)
    );
    assert!(
        pacer.provider("claude").unwrap().last_throttle_at.is_none(),
        "recovery must NOT write synthetic last_throttle_at"
    );

    // A real throttle 10 minutes after recovery MUST start at streak=1 (10m backoff), NOT 20m!
    clock.advance_mins(10);
    let t_th1 = clock.now();
    let th1 = pacer.handle_end_class("claude", &EndClass::Throttle, None, t_th1);
    assert_eq!(pacer.provider("claude").unwrap().throttle_streak, 1);
    assert_eq!(
        th1.provider_state.until(),
        Some(t_th1 + Duration::minutes(10))
    );

    // Backward clock jump (now < last_throttle_at): MUST NOT escalate throttle_streak!
    let t_back = t_th1 - Duration::minutes(5);
    let th_back = pacer.handle_end_class("claude", &EndClass::Throttle, None, t_back);
    assert_eq!(
        pacer.provider("claude").unwrap().throttle_streak,
        1,
        "backward clock jump must not escalate throttle_streak"
    );
    assert_eq!(
        th_back.provider_state.until(),
        Some(t_back + Duration::minutes(10))
    );
}

#[test]
fn mid_leg_window_reset_skips_zero_point_leg_record() {
    let clock = TestClock::from_rfc3339("2027-01-12T00:00:00Z").unwrap();
    let mut pacer = QuotaPacer::new(QuotaPacerConfig::default());
    pacer.register_provider("claude", vec!["week".into()], 4);

    // Record 3 normal legs of 1.0 point each.
    for i in 0..3 {
        pacer.record_leg_quota_usage(
            "claude",
            "build",
            &format!("leg-{i}"),
            "week",
            0.10,
            0.11,
            TokenCounts::default(),
            clock.now(),
        );
    }
    assert_eq!(pacer.leg_records().len(), 3);
    assert!((pacer.median_points_for_kind("claude", "build").unwrap() - 1.0).abs() < 1e-6);

    // Window resets mid-leg (`used_before = 0.80`, `used_after = 0.02`): MUST NOT push a 0-point leg!
    clock.advance_mins(30);
    let reset_time = clock.now();
    let eval = pacer.record_leg_quota_usage(
        "claude",
        "build",
        "leg-reset",
        "week",
        0.80,
        0.02,
        TokenCounts::default(),
        reset_time,
    );
    assert_eq!(eval.points, 0.0);
    assert!(!eval.usable_for_planning);
    assert_eq!(
        pacer.leg_records().len(),
        3,
        "mid-leg window reset must not insert a 0-point record"
    );
    assert!((pacer.median_points_for_kind("claude", "build").unwrap() - 1.0).abs() < 1e-6);
    assert_eq!(
        pacer.provider("claude").unwrap().last_leg_ended_at,
        Some(reset_time)
    );
}

#[test]
fn reserve_from_share_pct_validates_bounds_and_computes_complement() {
    assert!((reserve_from_share_pct(80.0).unwrap() - 0.20).abs() < 1e-12);
    assert!((reserve_from_share_pct(85.0).unwrap() - 0.15).abs() < 1e-12);
    assert!((reserve_from_share_pct(100.0).unwrap() - 0.0).abs() < 1e-12);
    assert!((reserve_from_share_pct(0.0).unwrap() - 1.0).abs() < 1e-12);
    assert!((reserve_from_share_pct(25.5).unwrap() - 0.745).abs() < 1e-12);

    // Invalid inputs return None.
    assert!(reserve_from_share_pct(-0.1).is_none());
    assert!(reserve_from_share_pct(100.1).is_none());
    assert!(reserve_from_share_pct(f64::NAN).is_none());
    assert!(reserve_from_share_pct(f64::INFINITY).is_none());
    assert!(reserve_from_share_pct(f64::NEG_INFINITY).is_none());
}

#[test]
fn evaluate_window_pace_with_share_enforces_share_cap_and_zero_share() {
    let opened = Utc.with_ymd_and_hms(2027, 1, 10, 0, 0, 0).unwrap();
    let resets = opened + Duration::days(7);
    let mid = opened + Duration::days(4); // ~57.1% elapsed

    // 80% share matches DEFAULT_RESERVE_Q = 0.20 when under share cap.
    let under_sample =
        WindowSample::from_probe_row(&week_sample("claude", 0.30, opened, mid), None);
    let eval_under =
        evaluate_window_pace_with_share(&under_sample, mid, 80.0, DEFAULT_BURST_B).unwrap();
    assert!(eval_under.allowed);
    assert!(eval_under.wake_at.is_none());

    // Zero share must ALWAYS refuse even at 0% used with positive burst_b.
    let zero_used = WindowSample::from_probe_row(&week_sample("claude", 0.0, opened, mid), None);
    let eval_zero_share =
        evaluate_window_pace_with_share(&zero_used, mid, 0.0, DEFAULT_BURST_B).unwrap();
    assert!(!eval_zero_share.allowed);
    assert_eq!(eval_zero_share.allowed_limit, 0.0);
    assert_eq!(eval_zero_share.wake_at, Some(resets));

    // At or above share_pct / 100.0 (e.g., 80% used on an 80% share slot, even near reset
    // where linear + burst would be 0.85) must be refused until reset!
    let near_reset = resets - Duration::hours(1);
    let at_cap =
        WindowSample::from_probe_row(&week_sample("claude", 0.80, opened, near_reset), None);
    let eval_at_cap =
        evaluate_window_pace_with_share(&at_cap, near_reset, 80.0, DEFAULT_BURST_B).unwrap();
    assert!(!eval_at_cap.allowed);
    assert!(eval_at_cap.allowed_limit <= 0.80 + 1e-12);
    assert_eq!(eval_at_cap.wake_at, Some(resets));

    let over_cap =
        WindowSample::from_probe_row(&week_sample("claude", 0.84, opened, near_reset), None);
    let eval_over_cap =
        evaluate_window_pace_with_share(&over_cap, near_reset, 80.0, DEFAULT_BURST_B).unwrap();
    assert!(!eval_over_cap.allowed);
    assert_eq!(eval_over_cap.wake_at, Some(resets));

    // Invalid share_pct returns None.
    assert!(evaluate_window_pace_with_share(&under_sample, mid, -5.0, DEFAULT_BURST_B).is_none());
    assert!(evaluate_window_pace_with_share(&under_sample, mid, 120.0, DEFAULT_BURST_B).is_none());
    assert!(
        evaluate_window_pace_with_share(&under_sample, mid, f64::NAN, DEFAULT_BURST_B).is_none()
    );
}

#[test]
fn slot_headroom_score_is_deterministic_bounded_and_prioritizes_headroom_and_expiring_windows() {
    let week_secs = 7 * 86_400;

    // Exhausted or zero-share or invalid inputs score strictly 0.0.
    assert_eq!(
        slot_headroom_score(0.80, 80.0, Some(3600), Some(week_secs)),
        0.0
    );
    assert_eq!(
        slot_headroom_score(0.95, 80.0, Some(3600), Some(week_secs)),
        0.0
    );
    assert_eq!(
        slot_headroom_score(0.0, 0.0, Some(3600), Some(week_secs)),
        0.0
    );
    assert_eq!(
        slot_headroom_score(f64::NAN, 80.0, Some(3600), Some(week_secs)),
        0.0
    );
    assert_eq!(
        slot_headroom_score(0.1, f64::INFINITY, Some(3600), Some(week_secs)),
        0.0
    );

    // Higher remaining share ratio scores higher at equal reset horizon.
    let s_high = slot_headroom_score(0.10, 80.0, Some(3 * 86_400), Some(week_secs));
    let s_low = slot_headroom_score(0.60, 80.0, Some(3 * 86_400), Some(week_secs));
    assert!(s_high > s_low, "expected {s_high} > {s_low}");
    assert!((0.0..=2.0).contains(&s_high));
    assert!((0.0..=2.0).contains(&s_low));

    // Equal remaining share ratio: expiring window scores strictly higher than fresh window.
    let s_expiring = slot_headroom_score(0.40, 80.0, Some(2 * 3600), Some(week_secs));
    let s_fresh = slot_headroom_score(0.40, 80.0, Some(6 * 86_400), Some(week_secs));
    assert!(
        s_expiring > s_fresh,
        "expiring window ({s_expiring}) must beat fresh window ({s_fresh}) at equal headroom"
    );
    assert!((0.0..=2.0).contains(&s_expiring));
    assert!((0.0..=2.0).contains(&s_fresh));

    // Score stays strictly within [0.0, 2.0] even at 0% used with 1s left.
    let s_max = slot_headroom_score(0.0, 100.0, Some(1), Some(week_secs));
    assert!((1.0..=2.0).contains(&s_max));
    assert_eq!(
        s_max,
        slot_headroom_score(0.0, 100.0, Some(1), Some(week_secs)),
        "must be pure and deterministic"
    );
}
