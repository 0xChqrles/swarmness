//! Integration & unit tests for M2-01 (classification fixtures), M2-02 (Codex adapter),
//! M2-03 (Antigravity `agy` adapter), and M2-04 (two-process isolation harness),
//! passing acceptance tests M2-T01 and M2-T04 completely without ever invoking real vendor plans.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use serde_json::json;
use tempfile::TempDir;

use hx_adapters::{
    build_agy_stub_adapter, build_codex_stub_adapter, detect_agy_quota_jump,
    ensure_no_forbidden_agy_flags, ensure_no_forbidden_codex_flags, exceeds_agy_context_ceiling,
    is_gemini_pool_model, is_process_group_alive, m2_classification_fixtures,
    parse_agy_quota_reset_duration, parse_agy_stream, parse_agy_usage_json,
    parse_codex_limit_reset_text, parse_codex_rate_limits_response, parse_codex_stream,
    run_agy_two_process_test, run_m2_t01_classification_suite,
    scenario_agy_bare_429_with_quota_left, scenario_agy_hang, scenario_agy_isolation_clean,
    scenario_agy_isolation_shared_conv_failure, scenario_agy_normal_leg,
    scenario_agy_soft_denied_exit_0, scenario_codex_clean_no_artifact, scenario_codex_hang,
    scenario_codex_normal_leg, scenario_codex_throttle_429, scenario_codex_usage_limit,
    verify_resumed_conversation_id, Adapter, AgyAdapter, AgyAdapterConfig, AgyIsolationConfig,
    AgyIsolationRecord, ClassifyContext, Clearance, Clock, CloseReason, CodexAdapter,
    CodexAdapterConfig, EndClass, EnvConfig, FixtureOrigin, LegCeilings, LegStartSpec,
    PreflightRefusalReason, ProviderKind, ProviderState, QuotaPacer, QuotaPacerConfig, StopReason,
    StubScenario, StubStep, TestClock, TokenCounts, DEFAULT_AGY_CONTEXT_LIMIT_TOKENS,
    DEFAULT_AGY_ISOLATION_TRIALS, DEFAULT_AGY_SESSION_CEILING, DEFAULT_AGY_VERSION,
    DEFAULT_CODEX_VERSION, UNLOCKED_AGY_SESSION_CEILING,
};

fn hx_stub_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hx-stub"))
}

fn make_leg_spec(dir: &Path, leg_id: &str, tool: &str, model: &str) -> LegStartSpec {
    let clone = dir.join(format!("clone_{leg_id}"));
    let raw_dir = dir.join(format!("raw_{leg_id}"));
    fs::create_dir_all(&clone).unwrap();
    fs::create_dir_all(&raw_dir).unwrap();
    fs::write(
        clone.join("brief.md"),
        "# Toy Brief\nImprove toy score by 0.5 units.\n",
    )
    .unwrap();
    LegStartSpec {
        leg: leg_id.to_string(),
        question: "q1".to_string(),
        tool: tool.to_string(),
        model: model.to_string(),
        clone,
        brief: PathBuf::from("brief.md"),
        raw_dir,
        ceilings: LegCeilings::default(),
        pack_env: BTreeMap::new(),
    }
}

// ===========================================================================
// M2-T01: Every limit text has a class (Claude, Codex, Antigravity)
// ===========================================================================

#[test]
fn m2_t01_complete_classification_fixture_suite_passes_all_three_tools() {
    // Fixed Sunday reference timestamp (2027-01-10T14:00:00Z).
    let now = Utc.with_ymd_and_hms(2027, 1, 10, 14, 0, 0).unwrap();
    let report = run_m2_t01_classification_suite(now);

    assert!(
        report.all_passed(),
        "M2-T01 classification failures: {:#?}",
        report.failed
    );

    // Every provider must have comprehensive coverage.
    assert!(
        report
            .per_provider_counts
            .get("claude")
            .copied()
            .unwrap_or(0)
            >= 18
    );
    assert!(
        report
            .per_provider_counts
            .get("codex")
            .copied()
            .unwrap_or(0)
            >= 15
    );
    assert!(report.per_provider_counts.get("agy").copied().unwrap_or(0) >= 16);

    // Verify all fixtures carry valid origin provenance and explicit assertions for key traps.
    let fixtures = m2_classification_fixtures(now);
    assert_eq!(fixtures.len(), report.total);
    for fix in &fixtures {
        assert!(
            !fix.origin_note.is_empty(),
            "fixture {} missing origin_note",
            fix.id
        );
        assert!(
            matches!(
                fix.origin,
                FixtureOrigin::Documented
                    | FixtureOrigin::Recorded
                    | FixtureOrigin::Reported
                    | FixtureOrigin::Invented
            ),
            "invalid origin on {}",
            fix.id
        );
    }

    // Spot-check mandatory M2-T01 texts from `docs/milestones/M2.md` & `docs/EVIDENCE.md` §4:
    let clock = TestClock::new(now);
    for (id, provider, expected_code, forbidden_code) in [
        (
            "codex_throttle_exceeded_retry_limit_429_turn_failed",
            ProviderKind::Codex,
            "THROTTLE",
            "QUOTA",
        ),
        (
            "codex_quota_turn_failed_usage_limit",
            ProviderKind::Codex,
            "QUOTA",
            "THROTTLE",
        ),
        (
            "agy_denied_soft_denial_stderr_exit_0",
            ProviderKind::Agy,
            "DENIED",
            "OK",
        ),
        (
            "claude_quota_api_retry_and_false_success_trap",
            ProviderKind::Claude,
            "QUOTA",
            "OK",
        ),
        (
            "claude_false_success_is_error_never_ok",
            ProviderKind::Claude,
            "ERROR",
            "OK",
        ),
        (
            "agy_throttle_bare_429_small_context_quota_left",
            ProviderKind::Agy,
            "THROTTLE",
            "QUOTA",
        ),
        (
            "agy_context_bare_429_large_context_quota_left",
            ProviderKind::Agy,
            "CONTEXT",
            "QUOTA",
        ),
    ] {
        let fix = fixtures
            .iter()
            .find(|f| f.id == id && f.provider == provider)
            .unwrap_or_else(|| panic!("missing required M2-T01 fixture {id}"));
        let actual = hx_adapters::classify_fixture(fix, &clock);
        assert_eq!(actual.code(), expected_code, "fixture {id} mismatch");
        assert_ne!(
            actual.code(),
            forbidden_code,
            "fixture {id} hit forbidden class"
        );
    }
}

// ===========================================================================
// M2-02: Codex adapter full 7-operation tests
// ===========================================================================

#[test]
fn m2_02_codex_args_flags_and_strict_env_allow_list() {
    let cfg = CodexAdapterConfig::default();
    let args = CodexAdapter::build_start_args(&cfg, "Solve toy problem", "gpt-5.2-codex").unwrap();

    assert_eq!(args[0], "exec");
    assert!(args.contains(&"--json".to_string()));
    assert!(args.contains(&"--sandbox".to_string()));
    assert!(args.contains(&"workspace-write".to_string()));
    assert!(args.contains(&"agents.max_threads=1".to_string()));
    assert!(args.contains(&"web_search=\"disabled\"".to_string()));
    assert!(args.contains(&"--model".to_string()));
    assert!(args.contains(&"gpt-5.2-codex".to_string()));
    assert_eq!(args.last().unwrap(), "Solve toy problem");

    // Resume uses `codex exec resume <SESSION_ID>`.
    let resume_args =
        CodexAdapter::build_resume_args(&cfg, "th-123", "Write result.json now").unwrap();
    assert_eq!(&resume_args[0..3], &["exec", "resume", "th-123"]);
    assert!(resume_args.contains(&"--json".to_string()));
    assert!(resume_args.contains(&"--sandbox".to_string()));
    assert!(resume_args.contains(&"workspace-write".to_string()));

    // Forbidden flags rejected.
    for bad in ["--cloud", "--env=prod", "--full-auto", "--trust", "--bare"] {
        assert!(
            ensure_no_forbidden_codex_flags(&[bad.to_string()]).is_err(),
            "flag {bad} must be rejected"
        );
    }

    // Strict env allow-list refuses OPENAI_API_KEY.
    let mut bad_pack_env = BTreeMap::new();
    bad_pack_env.insert("OPENAI_API_KEY".to_string(), "test-placeholder".to_string());
    assert!(CodexAdapter::build_leg_env(&cfg, &bad_pack_env).is_err());
}

#[test]
fn m2_02_codex_preflight_api_key_overflow_and_version_quarantine() {
    let tmp = TempDir::new().unwrap();
    let scen_path = tmp.path().join("codex_ok.json");
    scenario_codex_normal_leg()
        .write_to_path(&scen_path)
        .unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let leg = make_leg_spec(tmp.path(), "codex-pf", "codex", "");

    // 1. OPENAI_API_KEY in parent env -> preflight refuses, no process spawned.
    let mut bad_env = BTreeMap::new();
    bad_env.insert("OPENAI_API_KEY".to_string(), "placeholder-key".to_string());
    let adapter_api = CodexAdapter::new(CodexAdapterConfig {
        binary_path: hx_stub_bin(),
        pinned_version: DEFAULT_CODEX_VERSION.to_string(),
        doctor_passed_version: Some(DEFAULT_CODEX_VERSION.to_string()),
        overflow_attested_off: true,
        signed_in: true,
        parent_env_override: Some(bad_env),
        extra_args: vec!["--scenario".into(), scen_path.to_string_lossy().into()],
        clock: clock.clone(),
        ..CodexAdapterConfig::default()
    });
    let pf = adapter_api.preflight();
    assert!(!pf.ok);
    assert_eq!(pf.reason, Some(PreflightRefusalReason::ApiKeyPresent));
    assert_eq!(pf.detail.as_deref(), Some("OPENAI_API_KEY"));
    assert!(adapter_api.start(&leg).is_err());

    // 2. Version mismatch quarantines the adapter immediately.
    let adapter_drift =
        build_codex_stub_adapter(hx_stub_bin(), &scen_path, None, "0.999.0", clock.clone());
    let pf_drift = adapter_drift.preflight();
    assert!(!pf_drift.ok);
    assert_eq!(
        pf_drift.reason,
        Some(PreflightRefusalReason::VersionChanged)
    );
    let pf_after = adapter_drift.preflight();
    assert_eq!(pf_after.reason, Some(PreflightRefusalReason::Quarantined));
}

#[test]
fn m2_02_codex_normal_leg_resume_and_app_server_quota_probe() {
    let tmp = TempDir::new().unwrap();
    let first_path = tmp.path().join("no_artifact.json");
    let resume_path = tmp.path().join("normal.json");
    scenario_codex_clean_no_artifact()
        .write_to_path(&first_path)
        .unwrap();
    scenario_codex_normal_leg()
        .write_to_path(&resume_path)
        .unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let adapter = build_codex_stub_adapter(
        hx_stub_bin(),
        &first_path,
        Some(&resume_path),
        DEFAULT_CODEX_VERSION,
        clock,
    );

    // 1. Quota probe via `codex app-server` JSON-RPC `account/rateLimits/read` between legs.
    let rows = adapter
        .probe_quota()
        .expect("app-server quota probe should succeed between legs");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].provider, "codex");
    assert_eq!(rows[0].window, "week");
    assert!((rows[0].used_fraction.unwrap() - 0.25).abs() < 1e-6);
    assert_eq!(rows[0].source, "account/rateLimits/read");
    assert_eq!(rows[0].window_duration_secs, Some(7 * 86_400));

    // 2. Start leg -> clean exit without result.json -> NO_ARTIFACT; session id read from stream!
    let leg = make_leg_spec(tmp.path(), "codex-l1", "codex", "");
    let mut handle = adapter.start(&leg).unwrap();
    assert!(adapter
        .wait_for_exit(&mut handle, Duration::from_secs(5))
        .unwrap());
    assert_eq!(handle.session.as_deref(), Some("codex-thread-resume-42"));
    let first_class = adapter
        .classify(&handle, &ClassifyContext::default())
        .unwrap();
    assert_eq!(first_class, EndClass::NoArtifact);

    // 3. Resume inside the same leg -> edits clone & writes result.json -> OK!
    let mut resumed = adapter
        .resume(&handle, "Please write result.json and finish.")
        .unwrap();
    assert_eq!(resumed.session.as_deref(), Some("codex-thread-resume-42"));
    assert!(adapter
        .wait_for_exit(&mut resumed, Duration::from_secs(5))
        .unwrap());
    assert!(leg.clone.join("result.json").is_file());
    assert_eq!(
        fs::read_to_string(leg.clone.join("src/codex_candidate.txt")).unwrap(),
        "codex_opt=true\n"
    );

    let second_class = adapter
        .classify(
            &resumed,
            &ClassifyContext {
                artifact_valid: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(second_class, EndClass::Ok);
}

#[test]
fn m2_02_codex_serial_signin_blocks_concurrent_leg_and_in_flight_probe() {
    let tmp = TempDir::new().unwrap();
    let hang_path = tmp.path().join("codex_hang.json");
    scenario_codex_hang().write_to_path(&hang_path).unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let adapter = build_codex_stub_adapter(
        hx_stub_bin(),
        &hang_path,
        None,
        DEFAULT_CODEX_VERSION,
        clock,
    );

    let leg1 = make_leg_spec(tmp.path(), "codex-serial-1", "codex", "");
    let leg2 = make_leg_spec(tmp.path(), "codex-serial-2", "codex", "");

    let mut handle1 = adapter.start(&leg1).unwrap();
    assert!(is_process_group_alive(handle1.pgid));

    // While leg 1 runs:
    // (a) `probe_quota()` MUST be refused (serial `auth.json` rule, `06-adapters.md` §5 & `07-quota.md` §2.2).
    assert!(
        adapter.probe_quota().is_err(),
        "codex quota probe must not run concurrently with an active codex leg"
    );
    // (b) Starting a second concurrent Codex leg MUST be refused (D4).
    assert!(
        adapter.start(&leg2).is_err(),
        "concurrent codex exec leg must be refused to protect serial auth.json"
    );

    // Stop leg 1 -> serial lock releases -> quota probe succeeds again!
    adapter.stop(&mut handle1, StopReason::Hung).unwrap();
    assert!(!is_process_group_alive(handle1.pgid));
    assert_eq!(
        adapter
            .classify(&handle1, &ClassifyContext::default())
            .unwrap(),
        EndClass::Hung
    );

    let rows = adapter
        .probe_quota()
        .expect("probe_quota must work again once codex leg has ended");
    assert_eq!(rows.len(), 1);
    assert!((rows[0].used_fraction.unwrap() - 0.30).abs() < 1e-6);
}

#[test]
fn m2_02_codex_quota_vs_throttle_produce_different_waits_and_never_resend() {
    let tmp = TempDir::new().unwrap();
    let quota_path = tmp.path().join("codex_quota.json");
    let throttle_path = tmp.path().join("codex_throttle.json");
    scenario_codex_usage_limit()
        .write_to_path(&quota_path)
        .unwrap();
    scenario_codex_throttle_429()
        .write_to_path(&throttle_path)
        .unwrap();

    // Sunday 14:00Z: "try again at 3:45 PM" -> 15:45Z (105 minutes ahead + 1..5m jitter).
    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T14:00:00Z").unwrap());

    let adapter_q = build_codex_stub_adapter(
        hx_stub_bin(),
        &quota_path,
        None,
        DEFAULT_CODEX_VERSION,
        clock.clone(),
    );
    let leg_q = make_leg_spec(tmp.path(), "codex-q", "codex", "");
    let mut h_q = adapter_q.start(&leg_q).unwrap();
    assert!(adapter_q
        .wait_for_exit(&mut h_q, Duration::from_secs(5))
        .unwrap());
    let cls_q = adapter_q
        .classify(&h_q, &ClassifyContext::default())
        .unwrap();
    assert_eq!(
        cls_q,
        EndClass::Quota(Some(Utc.with_ymd_and_hms(2027, 1, 10, 15, 45, 0).unwrap()))
    );

    let adapter_t = build_codex_stub_adapter(
        hx_stub_bin(),
        &throttle_path,
        None,
        DEFAULT_CODEX_VERSION,
        clock.clone(),
    );
    let leg_t = make_leg_spec(tmp.path(), "codex-t", "codex", "");
    let mut h_t = adapter_t.start(&leg_t).unwrap();
    assert!(adapter_t
        .wait_for_exit(&mut h_t, Duration::from_secs(5))
        .unwrap());
    let cls_t = adapter_t
        .classify(&h_t, &ClassifyContext::default())
        .unwrap();
    assert_eq!(cls_t, EndClass::Throttle);

    // Feed both into `QuotaPacer` and verify distinct provider states/waits and never_resend_immediately.
    let mut pacer_q = QuotaPacer::new(QuotaPacerConfig::default());
    pacer_q.register_provider("codex", vec!["week".into()], 2);
    let act_q = pacer_q.handle_end_class("codex", &cls_q, None, clock.now());
    assert!(act_q.never_resend_immediately);
    assert!(matches!(
        act_q.provider_state,
        ProviderState::Closed {
            reason: CloseReason::Quota,
            ..
        }
    ));

    let mut pacer_t = QuotaPacer::new(QuotaPacerConfig::default());
    pacer_t.register_provider("codex", vec!["week".into()], 2);
    pacer_t.provider_mut("codex").unwrap().session_limit = 2;
    let act_t = pacer_t.handle_end_class("codex", &cls_t, None, clock.now());
    assert!(act_t.never_resend_immediately);
    assert_eq!(act_t.session_limit, 1, "throttle halves codex sessions");
    assert!(matches!(
        act_t.provider_state,
        ProviderState::Closed {
            reason: CloseReason::Throttle,
            ..
        }
    ));
    assert_ne!(act_q.provider_state.until(), act_t.provider_state.until());

    // Direct unit checks for Codex parsers.
    let now = clock.now();
    assert_eq!(
        parse_codex_limit_reset_text("You've hit your usage limit. Try again in 2h30m.", now),
        Some(now + ChronoDuration::minutes(150))
    );
    let rpc_json = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "usedPercent": 42.5,
            "windowDurationMins": 10080,
            "resetsAt": (now + ChronoDuration::days(5)).timestamp(),
            "rateLimitReachedType": null
        }
    })
    .to_string();
    let parsed_rl = parse_codex_rate_limits_response(&rpc_json, now).unwrap();
    assert_eq!(parsed_rl.len(), 1);
    assert!((parsed_rl[0].used_fraction.unwrap() - 0.425).abs() < 1e-6);
    assert_eq!(parsed_rl[0].window, "week");

    // Stream parser preserves harness clock timestamps, never vendor ones.
    let raw_stream = format!(
        "{}\n{}\n",
        json!({"type": "thread.started", "thread_id": "t1"}),
        json!({"type": "turn.completed", "usage": {"input_tokens": 500, "output_tokens": 80}})
    );
    let ps = parse_codex_stream(&raw_stream, "", Some(0), None, clock.as_ref());
    assert_eq!(ps.session_id.as_deref(), Some("t1"));
    assert!(ps.events.iter().all(|e| e.ts == now));
}

// ===========================================================================
// M2-03: Antigravity (`agy`) adapter full 7-operation tests
// ===========================================================================

#[test]
fn m2_03_agy_args_gemini_pool_only_and_usage_json_filtering() {
    let cfg = AgyAdapterConfig::default();
    assert_eq!(cfg.clearance, Clearance::Open);
    assert_eq!(cfg.context_limit_tokens, DEFAULT_AGY_CONTEXT_LIMIT_TOKENS);

    // Gemini-pool model succeeds.
    assert!(is_gemini_pool_model("gemini-2.5-pro"));
    assert!(is_gemini_pool_model(""));
    assert!(!is_gemini_pool_model("claude-opus-4"));
    assert!(!is_gemini_pool_model("gpt-5.2"));

    let args = AgyAdapter::build_start_args(&cfg, "Lift public piece", "gemini-2.5-pro").unwrap();
    assert!(args.contains(&"-p".to_string()));
    assert!(args.contains(&"--output-format".to_string()));
    assert!(args.contains(&"stream-json".to_string()));
    assert!(args.contains(&"--model".to_string()));
    assert!(args.contains(&"gemini-2.5-pro".to_string()));
    assert!(args.contains(&"--no-server".to_string()));
    assert!(!args.contains(&"--dangerously-skip-permissions".to_string()));

    // Non-Gemini vendor models MUST be refused (`06-adapters.md` §6).
    assert!(AgyAdapter::build_start_args(&cfg, "Solve", "claude-sonnet").is_err());
    assert!(AgyAdapter::build_start_args(&cfg, "Solve", "gpt-5").is_err());

    // Forbidden flags rejected.
    for bad in ["acp", "--bare", "--enable-telemetry"] {
        assert!(ensure_no_forbidden_agy_flags(&[bad.to_string()]).is_err());
    }

    // `agy usage --json` parser reads ONLY Gemini pool buckets and computes `used = 1 - remaining`.
    let now = Utc.with_ymd_and_hms(2027, 1, 10, 14, 0, 0).unwrap();
    let usage_json = json!({
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "id": "gemini",
                        "buckets": [
                            {"id": "gemini_five_hour", "remaining_fraction": 0.80, "reset_time": "2027-01-10T18:00:00Z"},
                            {"id": "gemini_weekly", "remaining_fraction": 0.65, "reset_time": "2027-01-17T00:00:00Z"}
                        ]
                    },
                    {
                        "id": "partner_claude",
                        "buckets": [
                            {"id": "claude_weekly", "remaining_fraction": 0.0, "reset_time": "2027-01-17T00:00:00Z"}
                        ]
                    }
                ]
            }
        }
    })
    .to_string();

    let rows = parse_agy_usage_json(&usage_json, now).unwrap();
    assert_eq!(rows.len(), 2, "non-Gemini buckets must be filtered out");
    let fh = rows.iter().find(|r| r.window == "five_hour").unwrap();
    let wk = rows.iter().find(|r| r.window == "week").unwrap();
    assert!((fh.used_fraction.unwrap() - 0.20).abs() < 1e-9);
    assert!((wk.used_fraction.unwrap() - 0.35).abs() < 1e-9);
    assert_eq!(fh.source, "agy usage --json");

    // Duration parser for `"Individual quota reached. ... Resets in 81h51m32s."`
    let parsed_reset =
        parse_agy_quota_reset_duration("Individual quota reached. Resets in 81h51m32s.", now)
            .unwrap();
    assert_eq!(
        parsed_reset,
        now + ChronoDuration::hours(81) + ChronoDuration::minutes(51) + ChronoDuration::seconds(32)
    );
}

#[test]
fn m2_03_agy_normal_soft_denial_bare_429_and_resume_mismatch() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T14:00:00Z").unwrap());

    // 1. Normal `open` leg + `agy usage --json` probe (verifies Gemini pool filtering on stub too!).
    let normal_path = tmp.path().join("agy_ok.json");
    scenario_agy_normal_leg()
        .write_to_path(&normal_path)
        .unwrap();
    let adapter_ok = build_agy_stub_adapter(
        hx_stub_bin(),
        &normal_path,
        None,
        DEFAULT_AGY_VERSION,
        clock.clone(),
    );
    assert_eq!(
        adapter_ok.effective_session_ceiling(),
        DEFAULT_AGY_SESSION_CEILING
    );

    let rows = adapter_ok
        .probe_quota()
        .expect("agy usage --json probe should succeed");
    assert_eq!(
        rows.len(),
        2,
        "only gemini five_hour & week buckets returned"
    );
    assert!(rows.iter().any(|r| r.window == "five_hour"));
    assert!(rows.iter().any(|r| r.window == "week"));

    let leg_ok = make_leg_spec(tmp.path(), "agy-ok", "agy", "gemini-2.5-pro");
    let mut h_ok = adapter_ok.start(&leg_ok).unwrap();
    assert!(adapter_ok
        .wait_for_exit(&mut h_ok, Duration::from_secs(5))
        .unwrap());
    assert_eq!(h_ok.session.as_deref(), Some("agy-conv-ok-1"));
    assert!(leg_ok.clone.join("result.json").is_file());
    assert_eq!(
        adapter_ok
            .classify(
                &h_ok,
                &ClassifyContext {
                    artifact_valid: true,
                    ..Default::default()
                }
            )
            .unwrap(),
        EndClass::Ok
    );

    // 2. Soft-denied tool call on stderr with exit code 0 + status SUCCESS -> DENIED (NEVER OK!).
    let denied_path = tmp.path().join("agy_denied.json");
    scenario_agy_soft_denied_exit_0()
        .write_to_path(&denied_path)
        .unwrap();
    let adapter_den = build_agy_stub_adapter(
        hx_stub_bin(),
        &denied_path,
        None,
        DEFAULT_AGY_VERSION,
        clock.clone(),
    );
    let leg_den = make_leg_spec(tmp.path(), "agy-den", "agy", "gemini-2.5-pro");
    let mut h_den = adapter_den.start(&leg_den).unwrap();
    assert!(adapter_den
        .wait_for_exit(&mut h_den, Duration::from_secs(5))
        .unwrap());
    assert_eq!(h_den.exit_code, Some(0));
    let cls_den = adapter_den
        .classify(
            &h_den,
            &ClassifyContext {
                artifact_valid: true, // DENIED MUST outrank OK (D31)!
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cls_den, EndClass::Denied);

    // 3. Bare 429 with quota left on small context (20k tokens) -> THROTTLE (never QUOTA!).
    let th_path = tmp.path().join("agy_429_small.json");
    scenario_agy_bare_429_with_quota_left(20_000)
        .write_to_path(&th_path)
        .unwrap();
    let adapter_th = build_agy_stub_adapter(
        hx_stub_bin(),
        &th_path,
        None,
        DEFAULT_AGY_VERSION,
        clock.clone(),
    );
    let leg_th = make_leg_spec(tmp.path(), "agy-th", "agy", "gemini-2.5-pro");
    let mut h_th = adapter_th.start(&leg_th).unwrap();
    assert!(adapter_th
        .wait_for_exit(&mut h_th, Duration::from_secs(5))
        .unwrap());
    assert_eq!(
        adapter_th
            .classify(&h_th, &ClassifyContext::default())
            .unwrap(),
        EndClass::Throttle
    );

    // 4. Bare 429 with quota left on large context (195k > 150k ceiling) -> CONTEXT (never QUOTA!).
    let ctx_path = tmp.path().join("agy_429_large.json");
    scenario_agy_bare_429_with_quota_left(195_000)
        .write_to_path(&ctx_path)
        .unwrap();
    let adapter_ctx = build_agy_stub_adapter(
        hx_stub_bin(),
        &ctx_path,
        None,
        DEFAULT_AGY_VERSION,
        clock.clone(),
    );
    let leg_ctx = make_leg_spec(tmp.path(), "agy-ctx", "agy", "gemini-2.5-pro");
    let mut h_ctx = adapter_ctx.start(&leg_ctx).unwrap();
    assert!(adapter_ctx
        .wait_for_exit(&mut h_ctx, Duration::from_secs(5))
        .unwrap());
    let parsed_ctx = adapter_ctx.events(&h_ctx).unwrap();
    assert!(exceeds_agy_context_ceiling(
        &parsed_ctx,
        DEFAULT_AGY_CONTEXT_LIMIT_TOKENS
    ));
    assert_eq!(
        adapter_ctx
            .classify(&h_ctx, &ClassifyContext::default())
            .unwrap(),
        EndClass::Context
    );

    // 5. Resume conversation-id mismatch detection (`06-adapters.md` §6 PROPOSED).
    let wrong_conv_stream = format!(
        "{}\n",
        json!({"type": "result", "conversation_id": "conv-OTHER", "status": "SUCCESS"})
    );
    let parsed_wrong = parse_agy_stream(&wrong_conv_stream, "", Some(0), None, clock.as_ref());
    assert!(verify_resumed_conversation_id("conv-ORIGINAL", &parsed_wrong).is_err());
    assert!(verify_resumed_conversation_id("conv-OTHER", &parsed_wrong).is_ok());

    // End-to-end classify on resumed handle with mismatched conversation id -> EndClass::Error.
    let mismatch_resume_scen = StubScenario {
        v: 1,
        imitates: "agy".to_string(),
        tool_version: DEFAULT_AGY_VERSION.to_string(),
        origin: "invented".to_string(),
        origin_note: Some("Resume returned different conversation id".to_string()),
        quota: Vec::new(),
        steps: vec![StubStep {
            stdout: Some(
                json!({"type": "result", "conversation_id": "agy-conv-HIJACKED", "status": "SUCCESS"})
                    .to_string(),
            ),
            ..Default::default()
        }],
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: None,
    };
    let mismatch_path = tmp.path().join("agy_resume_mismatch.json");
    mismatch_resume_scen.write_to_path(&mismatch_path).unwrap();
    let adapter_res = build_agy_stub_adapter(
        hx_stub_bin(),
        &normal_path,
        Some(&mismatch_path),
        DEFAULT_AGY_VERSION,
        clock,
    );
    let mut h_res = adapter_res.resume(&h_ok, "continue").unwrap();
    assert!(adapter_res
        .wait_for_exit(&mut h_res, Duration::from_secs(5))
        .unwrap());
    assert_eq!(
        adapter_res
            .classify(
                &h_res,
                &ClassifyContext {
                    artifact_valid: true,
                    ..Default::default()
                }
            )
            .unwrap(),
        EndClass::Error
    );
}

#[test]
fn m2_03_agy_quota_jump_detection_alerts_on_hidden_drain() {
    // Normal `lift` legs on `agy` cost ~0.4..0.5 points (median = 0.45).
    let history = [0.40, 0.45, 0.50, 0.45, 0.42];
    assert!(detect_agy_quota_jump("lift", 0.90, &history).is_none());

    // Hidden safety pre-check drain causes a leg to consume 1.80 points (> 3x median 0.45 = 1.35).
    let alert = detect_agy_quota_jump("lift", 1.80, &history)
        .expect("leg spending > 3x kind median must raise quota_jump_detected alert");
    assert_eq!(alert.code, "quota_jump_detected");
    assert!(alert.message.contains("agy"));

    // Also verified through `QuotaPacer::record_leg_quota_usage` after early-leg cap window!
    let clock = TestClock::from_rfc3339("2027-01-12T00:00:00Z").unwrap();
    let mut pacer = QuotaPacer::new(QuotaPacerConfig::default());
    pacer.register_provider("agy", vec!["five_hour".into(), "week".into()], 1);
    for i in 0..10 {
        let ev = pacer.record_leg_quota_usage(
            "agy",
            "lift",
            &format!("l-{i}"),
            "week",
            0.10,
            0.104, // 0.4 points
            TokenCounts::default(),
            clock.now(),
        );
        assert!(!ev.jump_alert);
    }
    let spike = pacer.record_leg_quota_usage(
        "agy",
        "lift",
        "l-spike",
        "week",
        0.10,
        0.115, // 1.5 points > 3 * 0.4 (1.2)
        TokenCounts::default(),
        clock.now(),
    );
    assert!(spike.jump_alert);
    assert_eq!(spike.alert.as_ref().unwrap().code, "quota_jump_detected");
}

// ===========================================================================
// M2-04 / M2-T04: Two `agy` processes stay apart (20/20 trials + ceiling + version bump)
// ===========================================================================

#[test]
fn m2_t04_two_agy_processes_pass_20_trials_unlock_ceiling_2_and_reset_on_version_bump() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(TestClock::from_rfc3339("2027-01-12T10:00:00Z").unwrap());

    let clean_scen = tmp.path().join("agy_iso_clean.json");
    scenario_agy_isolation_clean(DEFAULT_AGY_VERSION)
        .write_to_path(&clean_scen)
        .unwrap();

    let mut extra_env = BTreeMap::new();
    extra_env.insert("HX_STUB_TIME_SCALE".to_string(), "0".to_string());

    let iso_cfg = AgyIsolationConfig {
        binary_path: hx_stub_bin(),
        pinned_version: DEFAULT_AGY_VERSION.to_string(),
        use_no_server: true,
        model: Some("gemini-2.5-pro".to_string()),
        trials: DEFAULT_AGY_ISOLATION_TRIALS,
        env_config: EnvConfig::default(),
        extra_args: vec!["--scenario".into(), clean_scen.to_string_lossy().into()],
        extra_env,
        per_trial_timeout: Duration::from_secs(10),
        stop_grace: Duration::from_millis(200),
        clock: clock.clone(),
    };

    let record = run_agy_two_process_test(&iso_cfg, &tmp.path().join("iso_work"))
        .expect("20-trial isolation test should run cleanly");

    assert_eq!(record.trials_run, 20);
    assert_eq!(record.trials_passed, 20);
    assert!(record.passed);
    assert_eq!(record.resulting_ceiling, UNLOCKED_AGY_SESSION_CEILING);
    assert_eq!(record.ceiling_for_version(DEFAULT_AGY_VERSION), 2);
    assert_eq!(
        record.ceiling_for_version("1.6.4"),
        1,
        "different version must immediately reset ceiling to 1"
    );
    assert!(record.trials.iter().all(|t| {
        t.passed
            && t.a_saw_marker_a
            && t.b_saw_marker_b
            && !t.cross_talk_a_saw_b
            && !t.cross_talk_b_saw_a
            && !t.shared_conversation_id
            && t.conversation_id_a.is_some()
            && t.conversation_id_b.is_some()
    }));

    // Verify JSON persistence round-trip of the isolation record.
    let rec_path = tmp.path().join("agy_isolation_record.json");
    record.save_to_path(&rec_path).unwrap();
    let loaded = AgyIsolationRecord::load_from_path(&rec_path).unwrap();
    assert_eq!(loaded, record);

    // Build an `AgyAdapter` with a hanging scenario to test concurrency enforcement live!
    let hang_path = tmp.path().join("agy_hang_163.json");
    scenario_agy_hang(DEFAULT_AGY_VERSION)
        .write_to_path(&hang_path)
        .unwrap();
    let adapter =
        build_agy_stub_adapter(hx_stub_bin(), &hang_path, None, DEFAULT_AGY_VERSION, clock);

    // Before applying the isolation record: ceiling is 1 -> second concurrent leg REFUSED!
    assert_eq!(adapter.effective_session_ceiling(), 1);
    let leg1 = make_leg_spec(tmp.path(), "agy-c1", "agy", "gemini-2.5-pro");
    let leg2 = make_leg_spec(tmp.path(), "agy-c2", "agy", "gemini-2.5-pro");
    let mut h1 = adapter.start(&leg1).unwrap();
    assert!(
        adapter.start(&leg2).is_err(),
        "second concurrent agy leg must be refused while ceiling is 1"
    );
    adapter.stop(&mut h1, StopReason::OwnerStop).unwrap();

    // Apply the passing 20/20 record for 1.6.3 -> ceiling unlocks to 2 -> TWO concurrent legs allowed!
    assert_eq!(adapter.apply_isolation_record(loaded), 2);
    assert_eq!(adapter.effective_session_ceiling(), 2);

    let leg3 = make_leg_spec(tmp.path(), "agy-c3", "agy", "gemini-2.5-pro");
    let leg4 = make_leg_spec(tmp.path(), "agy-c4", "agy", "gemini-2.5-pro");
    let leg5 = make_leg_spec(tmp.path(), "agy-c5", "agy", "gemini-2.5-pro");
    let mut h3 = adapter.start(&leg3).unwrap();
    let mut h4 = adapter
        .start(&leg4)
        .expect("second concurrent agy leg should be allowed once ceiling=2 is unlocked");
    // A THIRD concurrent leg is still refused (ceiling is 2).
    assert!(adapter.start(&leg5).is_err());

    adapter.stop(&mut h3, StopReason::OwnerStop).unwrap();
    adapter.stop(&mut h4, StopReason::OwnerStop).unwrap();

    // Version bump to 1.6.4 clears the isolation record and resets ceiling immediately to 1!
    let ceiling_after_bump = adapter.update_pinned_version("1.6.4");
    assert_eq!(ceiling_after_bump, 1);
    assert_eq!(adapter.effective_session_ceiling(), 1);
    assert!(
        adapter.config_snapshot().isolation_record.is_none(),
        "version bump must clear old isolation record"
    );
    assert!(
        adapter.config_snapshot().quarantined,
        "version bump must quarantine until hx doctor passes"
    );
}

#[test]
fn m2_t04_failed_isolation_fixes_ceiling_at_1_and_refuses_second_concurrent_leg() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(TestClock::from_rfc3339("2027-01-12T11:00:00Z").unwrap());

    let fail_scen = tmp.path().join("agy_iso_fail.json");
    scenario_agy_isolation_shared_conv_failure(DEFAULT_AGY_VERSION)
        .write_to_path(&fail_scen)
        .unwrap();
    let cross_talk_file = tmp.path().join("cross_talk_bus.txt");

    let mut extra_env = BTreeMap::new();
    extra_env.insert("HX_STUB_TIME_SCALE".to_string(), "0".to_string());
    extra_env.insert(
        "HX_STUB_CROSS_TALK_FILE".to_string(),
        cross_talk_file.to_string_lossy().to_string(),
    );

    let iso_cfg = AgyIsolationConfig {
        binary_path: hx_stub_bin(),
        pinned_version: DEFAULT_AGY_VERSION.to_string(),
        use_no_server: true,
        model: Some("gemini-2.5-pro".to_string()),
        trials: DEFAULT_AGY_ISOLATION_TRIALS,
        env_config: EnvConfig::default(),
        extra_args: vec!["--scenario".into(), fail_scen.to_string_lossy().into()],
        extra_env,
        per_trial_timeout: Duration::from_secs(10),
        stop_grace: Duration::from_millis(200),
        clock: clock.clone(),
    };

    let record = run_agy_two_process_test(&iso_cfg, &tmp.path().join("iso_fail_work"))
        .expect("failing isolation run should return a structured failing record");

    assert_eq!(record.trials_run, 20);
    assert!(!record.passed);
    assert_eq!(record.trials_passed, 0);
    assert_eq!(record.resulting_ceiling, 1);
    assert!(record.trials.iter().all(|t| t.shared_conversation_id));

    // Apply failing record to `AgyAdapter` -> ceiling stays 1, second concurrent leg is REFUSED!
    let hang_path = tmp.path().join("agy_hang_fail.json");
    scenario_agy_hang(DEFAULT_AGY_VERSION)
        .write_to_path(&hang_path)
        .unwrap();
    let adapter =
        build_agy_stub_adapter(hx_stub_bin(), &hang_path, None, DEFAULT_AGY_VERSION, clock);
    assert_eq!(adapter.apply_isolation_record(record), 1);
    assert_eq!(adapter.effective_session_ceiling(), 1);

    let leg1 = make_leg_spec(tmp.path(), "agy-f1", "agy", "gemini-2.5-pro");
    let leg2 = make_leg_spec(tmp.path(), "agy-f2", "agy", "gemini-2.5-pro");
    let mut h1 = adapter.start(&leg1).unwrap();
    let second_err = adapter
        .start(&leg2)
        .expect_err("M2-T04: second concurrent agy leg MUST be refused when ceiling is fixed at 1");
    assert!(second_err.to_string().contains("ceiling"));
    // Also probe_quota during active leg is refused at ceiling 1.
    assert!(adapter.probe_quota().is_err());

    adapter.stop(&mut h1, StopReason::OwnerStop).unwrap();
}

// ===========================================================================
// Wave 1 adversarial audit regression tests (#9, #10, #11, #21)
// ===========================================================================

#[test]
fn codex_passes_double_dash_before_prompt_and_handles_dash_prefixed_brief() {
    let cfg = CodexAdapterConfig::default();
    let prompt = "---\ntitle: frontmatter\n---\n-bullet item";
    let start_args = CodexAdapter::build_start_args(&cfg, prompt, "gpt-5.2-codex").unwrap();
    let dd_pos = start_args
        .iter()
        .position(|a| a == "--")
        .expect("build_start_args must insert `--` before positional prompt");
    assert_eq!(start_args[dd_pos + 1], prompt);

    let resume_args = CodexAdapter::build_resume_args(&cfg, "th-1", "-continue now").unwrap();
    let res_dd_pos = resume_args
        .iter()
        .position(|a| a == "--")
        .expect("build_resume_args must insert `--` before positional msg");
    assert_eq!(resume_args[res_dd_pos + 1], "-continue now");

    // End-to-end spawn through hx-stub with a `---`-prefixed brief.md succeeds!
    let tmp = TempDir::new().unwrap();
    let scen_path = tmp.path().join("codex_dash_brief.json");
    scenario_codex_normal_leg()
        .write_to_path(&scen_path)
        .unwrap();
    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let adapter = build_codex_stub_adapter(
        hx_stub_bin(),
        &scen_path,
        None,
        DEFAULT_CODEX_VERSION,
        clock,
    );
    let leg = make_leg_spec(tmp.path(), "codex-dash", "codex", "");
    fs::write(leg.clone.join("brief.md"), prompt).unwrap();

    let mut handle = adapter.start(&leg).unwrap();
    assert!(adapter
        .wait_for_exit(&mut handle, Duration::from_secs(5))
        .unwrap());
    assert_eq!(
        adapter
            .classify(
                &handle,
                &ClassifyContext {
                    artifact_valid: true,
                    ..Default::default()
                }
            )
            .unwrap(),
        EndClass::Ok
    );
}

#[test]
fn codex_benign_auth_json_and_refresh_token_logs_do_not_trigger_auth_error() {
    let clock = TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap();
    let ok_stdout = format!(
        "{}\n{}\n",
        json!({"type": "thread.started", "thread_id": "t-benign"}),
        json!({"type": "turn.completed", "usage": {"input_tokens": 100, "output_tokens": 20}})
    );

    // Benign diagnostics mentioning `auth.json` and `refresh token` MUST NOT trigger EndClass::Auth!
    let benign_stderr = concat!(
        "INFO loaded credentials from /home/worker/.codex/auth.json\n",
        "DEBUG refresh token valid for 3500s\n",
    );
    let parsed_ok = parse_codex_stream(&ok_stdout, benign_stderr, Some(0), None, &clock);
    assert!(
        parsed_ok.auth_error.is_none(),
        "benign auth.json/refresh token diagnostics must not set auth_error: {:?}",
        parsed_ok.auth_error
    );
    let cls_ok = hx_adapters::classify_pure(&hx_adapters::ClassifyInput {
        parsed: parsed_ok,
        stderr: benign_stderr.to_string(),
        exit_code: Some(0),
        signal: None,
        stopped_by_harness: None,
        artifact_valid: true,
        parked_waiting: false,
        quota_probe: None,
        context_limit_tokens: None,
    });
    assert_eq!(cls_ok, EndClass::Ok);

    // Actual auth.json / refresh token failures MUST still trigger EndClass::Auth!
    for failure_line in [
        "ERROR: failed to read auth.json: file missing",
        "auth.json is corrupt or invalid",
        "refresh token expired (401 unauthorized)",
        "refresh token denied by server",
    ] {
        let parsed_err = parse_codex_stream(&ok_stdout, failure_line, Some(1), None, &clock);
        assert!(
            parsed_err.auth_error.is_some(),
            "failure line `{failure_line}` must set auth_error"
        );
    }
}

#[cfg(unix)]
#[test]
fn codex_app_server_drains_large_stderr_without_deadlock_and_enforces_timeout() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());

    // 1. Noisy app-server that writes >128 KiB to stderr BEFORE replying on stdout.
    //    Without concurrent stderr draining, this deadlocks on the 64 KiB pipe buffer!
    let noisy_bin = tmp.path().join("noisy_codex.sh");
    fs::write(
        &noisy_bin,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "0.177.4 (codex-noisy)"
  exit 0
fi
if [ "$1" = "app-server" ]; then
  # Write >128 KiB to stderr before reading stdin or replying on stdout.
  i=0
  line="0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
  while [ $i -lt 2200 ]; do
    echo "$line" >&2
    i=$((i + 1))
  done
  read -r _initialize
  echo '{"id":0,"result":{}}'
  read -r _initialized
  read -r _req
  echo '{"jsonrpc":"2.0","id":1,"result":{"usedPercent":25.0,"windowDurationMins":10080,"resetsAt":1800000000}}'
  exit 0
fi
"#,
    )
    .unwrap();
    let mut perms = fs::metadata(&noisy_bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&noisy_bin, perms).unwrap();

    let adapter_noisy = CodexAdapter::new(CodexAdapterConfig {
        binary_path: noisy_bin,
        pinned_version: DEFAULT_CODEX_VERSION.to_string(),
        doctor_passed_version: Some(DEFAULT_CODEX_VERSION.to_string()),
        overflow_attested_off: true,
        signed_in: true,
        stop_grace_ms: 50,
        clock: clock.clone(),
        ..CodexAdapterConfig::default()
    });
    adapter_noisy.set_probe_timeout(Duration::from_secs(5));
    let rows = adapter_noisy
        .probe_quota()
        .expect("app-server probe must drain >128 KiB stderr without pipe deadlock");
    assert_eq!(rows.len(), 1);
    assert!((rows[0].used_fraction.unwrap() - 0.25).abs() < 1e-6);

    // 2. Hung app-server and hung `--version` MUST time out and terminate process group promptly!
    let hung_bin = tmp.path().join("hung_codex.sh");
    fs::write(&hung_bin, "#!/bin/sh\nsleep 30\n").unwrap();
    let mut perms2 = fs::metadata(&hung_bin).unwrap().permissions();
    perms2.set_mode(0o755);
    fs::set_permissions(&hung_bin, perms2).unwrap();

    let adapter_hung = CodexAdapter::new(CodexAdapterConfig {
        binary_path: hung_bin,
        pinned_version: DEFAULT_CODEX_VERSION.to_string(),
        doctor_passed_version: Some(DEFAULT_CODEX_VERSION.to_string()),
        overflow_attested_off: true,
        signed_in: true,
        stop_grace_ms: 50,
        clock,
        ..CodexAdapterConfig::default()
    });
    adapter_hung.set_probe_timeout(Duration::from_millis(200));

    let t0 = std::time::Instant::now();
    let err = adapter_hung.probe_quota().unwrap_err();
    assert!(err.to_string().contains("timed out"));
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "app-server timeout took too long: {:?}",
        t0.elapsed()
    );

    let t1 = std::time::Instant::now();
    let pf = adapter_hung.preflight();
    assert!(!pf.ok);
    assert!(t1.elapsed() < Duration::from_secs(3));
}

#[test]
fn codex_and_agy_concurrent_start_enforces_atomic_slot_reservation() {
    use std::sync::Barrier;

    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());

    // 1. Codex: 6 threads race on start() at a barrier -> EXACTLY 1 succeeds (D4 serial auth.json).
    let codex_hang = tmp.path().join("codex_race_hang.json");
    scenario_codex_hang().write_to_path(&codex_hang).unwrap();
    let codex_adapter = Arc::new(build_codex_stub_adapter(
        hx_stub_bin(),
        &codex_hang,
        None,
        DEFAULT_CODEX_VERSION,
        clock.clone(),
    ));
    let n_threads = 6;
    let barrier = Arc::new(Barrier::new(n_threads));
    let mut joins = Vec::new();
    for i in 0..n_threads {
        let adapter = codex_adapter.clone();
        let bar = barrier.clone();
        let leg = make_leg_spec(tmp.path(), &format!("cx-race-{i}"), "codex", "");
        joins.push(std::thread::spawn(move || {
            bar.wait();
            adapter.start(&leg)
        }));
    }
    let mut codex_handles = Vec::new();
    for j in joins {
        if let Ok(h) = j.join().unwrap() {
            codex_handles.push(h);
        }
    }
    assert_eq!(
        codex_handles.len(),
        1,
        "exactly one concurrent Codex start() may succeed under D4 serial auth.json rule"
    );
    for mut h in codex_handles {
        codex_adapter.stop(&mut h, StopReason::OwnerStop).unwrap();
        assert_eq!(h.signal, Some(15));
    }

    // 2. Agy at ceiling 1: 6 threads race -> EXACTLY 1 succeeds.
    let agy_hang = tmp.path().join("agy_race_hang.json");
    scenario_agy_hang(DEFAULT_AGY_VERSION)
        .write_to_path(&agy_hang)
        .unwrap();
    let agy_adapter = Arc::new(build_agy_stub_adapter(
        hx_stub_bin(),
        &agy_hang,
        None,
        DEFAULT_AGY_VERSION,
        clock.clone(),
    ));
    let barrier1 = Arc::new(Barrier::new(n_threads));
    let mut agy_joins1 = Vec::new();
    for i in 0..n_threads {
        let adapter = agy_adapter.clone();
        let bar = barrier1.clone();
        let leg = make_leg_spec(
            tmp.path(),
            &format!("agy-race1-{i}"),
            "agy",
            "gemini-2.5-pro",
        );
        agy_joins1.push(std::thread::spawn(move || {
            bar.wait();
            adapter.start(&leg)
        }));
    }
    let mut agy_handles1 = Vec::new();
    for j in agy_joins1 {
        if let Ok(h) = j.join().unwrap() {
            agy_handles1.push(h);
        }
    }
    assert_eq!(
        agy_handles1.len(),
        1,
        "exactly one concurrent Agy start() may succeed at ceiling 1"
    );
    for mut h in agy_handles1 {
        agy_adapter.stop(&mut h, StopReason::OwnerStop).unwrap();
        assert_eq!(h.signal, Some(15));
    }

    // 3. Agy at ceiling 2 (valid 20/20 isolation record): 6 threads race -> EXACTLY 2 succeed!
    let pass_record = AgyIsolationRecord {
        v: 1,
        tool: "agy".to_string(),
        tool_version: DEFAULT_AGY_VERSION.to_string(),
        use_no_server: true,
        trials_run: DEFAULT_AGY_ISOLATION_TRIALS,
        trials_passed: DEFAULT_AGY_ISOLATION_TRIALS,
        passed: true,
        resulting_ceiling: UNLOCKED_AGY_SESSION_CEILING,
        checked_at: clock.now(),
        trials: Vec::new(),
    };
    assert_eq!(agy_adapter.apply_isolation_record(pass_record), 2);
    let barrier2 = Arc::new(Barrier::new(n_threads));
    let mut agy_joins2 = Vec::new();
    for i in 0..n_threads {
        let adapter = agy_adapter.clone();
        let bar = barrier2.clone();
        let leg = make_leg_spec(
            tmp.path(),
            &format!("agy-race2-{i}"),
            "agy",
            "gemini-2.5-pro",
        );
        agy_joins2.push(std::thread::spawn(move || {
            bar.wait();
            adapter.start(&leg)
        }));
    }
    let mut agy_handles2 = Vec::new();
    for j in agy_joins2 {
        if let Ok(h) = j.join().unwrap() {
            agy_handles2.push(h);
        }
    }
    assert_eq!(
        agy_handles2.len(),
        2,
        "exactly two concurrent Agy start() calls may succeed at ceiling 2"
    );
    for mut h in agy_handles2 {
        agy_adapter.stop(&mut h, StopReason::OwnerStop).unwrap();
        assert_eq!(h.signal, Some(15));
    }
}

#[test]
fn codex_and_agy_resume_preserve_pack_env_and_number_audit_files() {
    let tmp = TempDir::new().unwrap();
    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());

    // Codex double resume: pack_env preserved & resume_1 / resume_2 files never overwrite each other.
    let cx_first = tmp.path().join("cx_first.json");
    let cx_res = tmp.path().join("cx_res.json");
    scenario_codex_clean_no_artifact()
        .write_to_path(&cx_first)
        .unwrap();
    scenario_codex_normal_leg().write_to_path(&cx_res).unwrap();
    let cx_adapter = build_codex_stub_adapter(
        hx_stub_bin(),
        &cx_first,
        Some(&cx_res),
        DEFAULT_CODEX_VERSION,
        clock.clone(),
    );
    let mut cx_leg = make_leg_spec(tmp.path(), "cx-res-seq", "codex", "");
    cx_leg
        .pack_env
        .insert("HX_PACK_MODE".to_string(), "bench".to_string());
    let mut h = cx_adapter.start(&cx_leg).unwrap();
    assert!(cx_adapter
        .wait_for_exit(&mut h, Duration::from_secs(5))
        .unwrap());
    let mut r1 = cx_adapter.resume(&h, "step 1").unwrap();
    assert!(cx_adapter
        .wait_for_exit(&mut r1, Duration::from_secs(5))
        .unwrap());
    assert_eq!(
        r1.raw_stdout.file_name().and_then(|n| n.to_str()),
        Some("resume_1_stdout.jsonl")
    );
    assert_eq!(
        r1.pack_env.get("HX_PACK_MODE").map(String::as_str),
        Some("bench")
    );
    let r1_text = fs::read_to_string(&r1.raw_stdout).unwrap();
    let mut r2 = cx_adapter.resume(&r1, "step 2").unwrap();
    assert!(cx_adapter
        .wait_for_exit(&mut r2, Duration::from_secs(5))
        .unwrap());
    assert_eq!(
        r2.raw_stdout.file_name().and_then(|n| n.to_str()),
        Some("resume_2_stdout.jsonl")
    );
    assert_eq!(
        r2.pack_env.get("HX_PACK_MODE").map(String::as_str),
        Some("bench")
    );
    assert_eq!(fs::read_to_string(&r1.raw_stdout).unwrap(), r1_text);

    // Agy double resume: pack_env preserved & resume_1 / resume_2 files never overwrite each other.
    let agy_ok = tmp.path().join("agy_res_ok.json");
    scenario_agy_normal_leg().write_to_path(&agy_ok).unwrap();
    let agy_adapter = build_agy_stub_adapter(
        hx_stub_bin(),
        &agy_ok,
        Some(&agy_ok),
        DEFAULT_AGY_VERSION,
        clock,
    );
    let mut agy_leg = make_leg_spec(tmp.path(), "agy-res-seq", "agy", "gemini-2.5-pro");
    agy_leg
        .pack_env
        .insert("HX_PACK_OPEN".to_string(), "1".to_string());
    let mut ah = agy_adapter.start(&agy_leg).unwrap();
    assert!(agy_adapter
        .wait_for_exit(&mut ah, Duration::from_secs(5))
        .unwrap());
    let mut ar1 = agy_adapter.resume(&ah, "step 1").unwrap();
    assert!(agy_adapter
        .wait_for_exit(&mut ar1, Duration::from_secs(5))
        .unwrap());
    assert_eq!(
        ar1.raw_stdout.file_name().and_then(|n| n.to_str()),
        Some("resume_1_stdout.jsonl")
    );
    assert_eq!(
        ar1.pack_env.get("HX_PACK_OPEN").map(String::as_str),
        Some("1")
    );
    let ar1_text = fs::read_to_string(&ar1.raw_stdout).unwrap();
    let mut ar2 = agy_adapter.resume(&ar1, "step 2").unwrap();
    assert!(agy_adapter
        .wait_for_exit(&mut ar2, Duration::from_secs(5))
        .unwrap());
    assert_eq!(
        ar2.raw_stdout.file_name().and_then(|n| n.to_str()),
        Some("resume_2_stdout.jsonl")
    );
    assert_eq!(
        ar2.pack_env.get("HX_PACK_OPEN").map(String::as_str),
        Some("1")
    );
    assert_eq!(fs::read_to_string(&ar1.raw_stdout).unwrap(), ar1_text);
}

#[test]
fn agy_sha256_mismatch_clears_isolation_record_and_bucket_filter_is_strict_gemini_allowlist() {
    let tmp = TempDir::new().unwrap();
    let scen_path = tmp.path().join("agy_sha.json");
    scenario_agy_normal_leg().write_to_path(&scen_path).unwrap();
    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());

    let pass_record = AgyIsolationRecord {
        v: 1,
        tool: "agy".to_string(),
        tool_version: DEFAULT_AGY_VERSION.to_string(),
        use_no_server: true,
        trials_run: DEFAULT_AGY_ISOLATION_TRIALS,
        trials_passed: DEFAULT_AGY_ISOLATION_TRIALS,
        passed: true,
        resulting_ceiling: UNLOCKED_AGY_SESSION_CEILING,
        checked_at: clock.now(),
        trials: Vec::new(),
    };

    let adapter = AgyAdapter::new(AgyAdapterConfig {
        binary_path: hx_stub_bin(),
        pinned_version: DEFAULT_AGY_VERSION.to_string(),
        pinned_sha256: Some(
            "0000000000000000000000000000000000000000000000000000000000000000".into(),
        ),
        doctor_passed_version: Some(DEFAULT_AGY_VERSION.to_string()),
        overflow_attested_off: true,
        signed_in: true,
        isolation_record: Some(pass_record),
        extra_args: vec!["--scenario".into(), scen_path.to_string_lossy().into()],
        clock: clock.clone(),
        ..AgyAdapterConfig::default()
    });
    assert_eq!(adapter.effective_session_ceiling(), 2);

    // SHA-256 mismatch MUST quarantine AND clear isolation_record (ceiling resets to 1)!
    let pf = adapter.preflight();
    assert!(!pf.ok);
    assert_eq!(pf.reason, Some(PreflightRefusalReason::VersionChanged));
    assert_eq!(
        adapter.effective_session_ceiling(),
        DEFAULT_AGY_SESSION_CEILING,
        "SHA-256 mismatch must clear isolation_record and reset ceiling to 1"
    );

    // Strict Gemini allow-list rejects opus/sonnet/haiku/codex/generic buckets on unnamed groups!
    let now = clock.now();
    let usage_json = json!({
        "command": {
            "data": {
                "groups": [
                    {
                        "id": "",
                        "buckets": [
                            {"id": "opus_weekly", "remaining_fraction": 0.0, "reset_time": "2027-01-17T00:00:00Z"},
                            {"id": "sonnet_5h", "remaining_fraction": 0.1, "reset_time": "2027-01-10T18:00:00Z"},
                            {"id": "haiku_weekly", "remaining_fraction": 0.2, "reset_time": "2027-01-17T00:00:00Z"},
                            {"id": "codex_5h", "remaining_fraction": 0.3, "reset_time": "2027-01-10T18:00:00Z"},
                            {"id": "weekly", "remaining_fraction": 0.4, "reset_time": "2027-01-17T00:00:00Z"},
                            {"id": "gemini_five_hour", "remaining_fraction": 0.75, "reset_time": "2027-01-10T18:00:00Z"}
                        ]
                    },
                    {
                        "id": "gemini_pool",
                        "buckets": [
                            {"id": "weekly", "remaining_fraction": 0.60, "reset_time": "2027-01-17T00:00:00Z"},
                            {"id": "opus_override", "remaining_fraction": 0.0, "reset_time": "2027-01-17T00:00:00Z"}
                        ]
                    }
                ]
            }
        }
    })
    .to_string();
    let rows = parse_agy_usage_json(&usage_json, now).unwrap();
    assert_eq!(
        rows.len(),
        2,
        "only explicit Gemini buckets may pass the allow-list; got {rows:?}"
    );
    let fh = rows.iter().find(|r| r.window == "five_hour").unwrap();
    let wk = rows.iter().find(|r| r.window == "week").unwrap();
    assert!((fh.used_fraction.unwrap() - 0.25).abs() < 1e-9);
    assert!((wk.used_fraction.unwrap() - 0.40).abs() < 1e-9);
}

#[cfg(unix)]
#[test]
fn agy_version_and_quota_probe_enforce_bounded_timeout() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let slow_bin = tmp.path().join("slow_agy.sh");
    fs::write(&slow_bin, "#!/bin/sh\nsleep 30\n").unwrap();
    let mut perms = fs::metadata(&slow_bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&slow_bin, perms).unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let adapter = AgyAdapter::new(AgyAdapterConfig {
        binary_path: slow_bin,
        pinned_version: DEFAULT_AGY_VERSION.to_string(),
        doctor_passed_version: Some(DEFAULT_AGY_VERSION.to_string()),
        overflow_attested_off: true,
        signed_in: true,
        stop_grace_ms: 50,
        clock,
        ..AgyAdapterConfig::default()
    });
    adapter.set_probe_timeout(Duration::from_millis(200));

    let t0 = std::time::Instant::now();
    let pf = adapter.preflight();
    assert!(!pf.ok);
    assert!(t0.elapsed() < Duration::from_secs(3));

    let t1 = std::time::Instant::now();
    let err = adapter.probe_quota().unwrap_err();
    assert!(err.to_string().contains("timed out"));
    assert!(t1.elapsed() < Duration::from_secs(3));
}
