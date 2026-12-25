//! Integration & unit tests for M1-04 (`hx-stub` + `TestClock`) and M1-05 (`ClaudeAdapter`),
//! covering M1-T01a..l, M1-T02, M1-T03a, D30, and D31.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use chrono::{FixedOffset, Local, NaiveTime, TimeZone, Utc};
use serde_json::json;
use tempfile::TempDir;

use hx_adapters::{
    build_claude_stub_adapter, classify_pure, ensure_no_bare_flag, is_forbidden_api_key_var,
    is_process_group_alive, parse_claude_limit_reset_text, parse_claude_limit_reset_text_in_tz,
    parse_claude_status_line, parse_claude_stream, scenario_m1_t01a_quota_with_reset,
    scenario_m1_t01b_quota_without_reset, scenario_m1_t01c_throttle_with_quota_left,
    scenario_m1_t01d_bare_429_large_context, scenario_m1_t01e_clean_exit_no_artifact,
    scenario_m1_t01f_silent_hang, scenario_m1_t01g_always_fail, scenario_m1_t01h_safeguard_refusal,
    scenario_m1_t01i_auth_lost, scenario_m1_t01j_denied_tool_exit_0,
    scenario_m1_t01l_version_mismatch, scenario_m1_t02_ignore_sigterm,
    scenario_normal_leg_with_write_and_ask, Adapter, AllowListEnvBuilder, ClassifyContext,
    ClassifyInput, ClaudeAdapter, ClaudeAdapterConfig, Clearance, Clock, EndClass, EnvConfig,
    LegCeilings, LegStartSpec, LimitWhat, NormalEventKind, PreflightRefusalReason, QuotaProbeMode,
    QuotaProbeRow, StopReason, StubAskStep, StubScenario, TestClock,
};

fn hx_stub_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hx-stub"))
}

fn make_leg_spec(dir: &Path, leg_id: &str) -> LegStartSpec {
    let clone = dir.join("clone");
    let raw_dir = dir.join("raw");
    fs::create_dir_all(&clone).unwrap();
    fs::create_dir_all(&raw_dir).unwrap();
    fs::write(
        clone.join("brief.md"),
        "# Toy Brief\nImprove toy metric by 1.0.\n",
    )
    .unwrap();
    LegStartSpec {
        leg: leg_id.to_string(),
        question: "q1".to_string(),
        tool: "claude".to_string(),
        model: "sonnet".to_string(),
        clone,
        brief: PathBuf::from("brief.md"),
        raw_dir,
        ceilings: LegCeilings::default(),
        pack_env: BTreeMap::new(),
    }
}

fn run_stub_scenario(
    scenario: &StubScenario,
    ctx: ClassifyContext,
) -> (
    EndClass,
    hx_adapters::ParsedStream,
    hx_adapters::SessionHandle,
    TempDir,
) {
    let tmp = TempDir::new().unwrap();
    let scen_path = tmp.path().join("scenario.json");
    scenario.write_to_path(&scen_path).unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let adapter = build_claude_stub_adapter(hx_stub_bin(), &scen_path, None, "2.1.358", clock);
    let leg = make_leg_spec(tmp.path(), "l1");

    let mut handle = adapter.start(&leg).expect("start should succeed");
    assert!(
        adapter
            .wait_for_exit(&mut handle, Duration::from_secs(5))
            .unwrap(),
        "stub process should finish promptly"
    );

    let parsed = adapter.events(&handle).unwrap();
    let class = adapter.classify(&handle, &ctx).unwrap();
    (class, parsed, handle, tmp)
}

#[test]
fn m1_t01a_quota_with_reset_and_d31_success_is_error_trap() {
    let reset_dt = Utc.with_ymd_and_hms(2027, 1, 11, 0, 0, 0).unwrap();
    let scenario = scenario_m1_t01a_quota_with_reset(reset_dt.timestamp());

    let (class, parsed, handle, _tmp) = run_stub_scenario(&scenario, ClassifyContext::default());

    // D31: exit code 0 + subtype "success" + is_error: true MUST NOT be Ok!
    assert_eq!(handle.exit_code, Some(0));
    assert_eq!(class, EndClass::Quota(Some(reset_dt)));

    // Raw audit files exist on disk.
    assert!(handle.raw_stdout.is_file());
    assert!(handle.raw_stderr.is_file());

    // Normalised stream contains `limit(quota)` and `end(reported="success", is_error=true)`.
    assert!(parsed.events.iter().any(|e| matches!(
        e.kind,
        NormalEventKind::Limit {
            what: LimitWhat::Quota,
            resets_at: Some(r),
            ..
        } if r == reset_dt
    )));
    assert!(parsed.events.iter().any(|e| matches!(
        &e.kind,
        NormalEventKind::End {
            reported: Some(r),
            is_error: true,
            ..
        } if r == "success"
    )));
}

#[test]
fn m1_t01b_quota_without_reset_probes_and_returns_quota_none() {
    let scenario = scenario_m1_t01b_quota_without_reset();
    let (class, _parsed, _handle, _tmp) = run_stub_scenario(&scenario, ClassifyContext::default());
    assert_eq!(class, EndClass::Quota(None));
}

#[test]
fn m1_t01c_throttle_with_quota_left() {
    let scenario = scenario_m1_t01c_throttle_with_quota_left();
    let (class, parsed, _handle, _tmp) = run_stub_scenario(&scenario, ClassifyContext::default());
    assert_eq!(class, EndClass::Throttle);
    assert!(parsed.events.iter().any(|e| matches!(
        e.kind,
        NormalEventKind::Limit {
            what: LimitWhat::Throttle,
            ..
        }
    )));
}

#[test]
fn m1_t01d_bare_429_large_context_with_quota_left() {
    let scenario = scenario_m1_t01d_bare_429_large_context();
    let (class, parsed, _handle, _tmp) = run_stub_scenario(&scenario, ClassifyContext::default());
    assert_eq!(parsed.effective_input_tokens(), 195_000);
    assert_eq!(class, EndClass::Context);
}

#[test]
fn m1_t01e_clean_exit_no_artifact_and_resume_continuation() {
    let tmp = TempDir::new().unwrap();
    let scen_path = tmp.path().join("first.json");
    let resume_path = tmp.path().join("resume.json");

    scenario_m1_t01e_clean_exit_no_artifact()
        .write_to_path(&scen_path)
        .unwrap();
    scenario_normal_leg_with_write_and_ask(None)
        .write_to_path(&resume_path)
        .unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let adapter = build_claude_stub_adapter(
        hx_stub_bin(),
        &scen_path,
        Some(&resume_path),
        "2.1.358",
        clock,
    );
    let leg = make_leg_spec(tmp.path(), "l-resume");

    let mut first_handle = adapter.start(&leg).unwrap();
    assert!(adapter
        .wait_for_exit(&mut first_handle, Duration::from_secs(5))
        .unwrap());
    let first_class = adapter
        .classify(&first_handle, &ClassifyContext::default())
        .unwrap();
    assert_eq!(first_class, EndClass::NoArtifact);

    // One continuation inside the same leg via `resume()`.
    let mut second_handle = adapter
        .resume(
            &first_handle,
            "Please write result.json and call ./ask done.",
        )
        .unwrap();
    assert_eq!(second_handle.leg, first_handle.leg);
    assert_eq!(second_handle.session, first_handle.session);
    assert!(adapter
        .wait_for_exit(&mut second_handle, Duration::from_secs(5))
        .unwrap());
    assert!(
        leg.clone.join("result.json").is_file(),
        "resume must execute inside leg.clone"
    );

    let second_class = adapter
        .classify(
            &second_handle,
            &ClassifyContext {
                artifact_valid: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(second_class, EndClass::Ok);
}

#[test]
fn m1_t01f_silent_hang_stopped_by_process_group_and_parked_exempt() {
    let tmp = TempDir::new().unwrap();
    let scen_path = tmp.path().join("hang.json");
    scenario_m1_t01f_silent_hang()
        .write_to_path(&scen_path)
        .unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let adapter =
        build_claude_stub_adapter(hx_stub_bin(), &scen_path, None, "2.1.358", clock.clone());
    let leg = make_leg_spec(tmp.path(), "l-hang");

    let mut handle = adapter.start(&leg).unwrap();
    assert!(is_process_group_alive(handle.pgid));

    // Simulate 15+ minutes of silence in 0ms using virtual TestClock.
    clock.advance_mins(20);
    adapter.stop(&mut handle, StopReason::Hung).unwrap();

    assert!(
        !is_process_group_alive(handle.pgid),
        "entire process group must be terminated"
    );
    // Calling stop() again is idempotent.
    adapter.stop(&mut handle, StopReason::Hung).unwrap();

    let class = adapter
        .classify(&handle, &ClassifyContext::default())
        .unwrap();
    assert_eq!(class, EndClass::Hung);

    // A parked leg (`parked_waiting: true`) is exempt from HUNG and classifies as OK.
    let parked_class = adapter
        .classify(
            &handle,
            &ClassifyContext {
                artifact_valid: false,
                parked_waiting: true,
                quota_probe: None,
            },
        )
        .unwrap();
    assert_eq!(parked_class, EndClass::Ok);
}

#[test]
fn m1_t01g_always_fail_returns_error() {
    let scenario = scenario_m1_t01g_always_fail();
    let (class, _parsed, _handle, _tmp) = run_stub_scenario(&scenario, ClassifyContext::default());
    assert_eq!(class, EndClass::Error);
}

#[test]
fn m1_t01h_safeguard_refusal_returns_refused() {
    let scenario = scenario_m1_t01h_safeguard_refusal();
    let (class, _parsed, _handle, _tmp) = run_stub_scenario(&scenario, ClassifyContext::default());
    assert_eq!(class, EndClass::Refused);
}

#[test]
fn m1_t01i_auth_lost_returns_auth() {
    let scenario = scenario_m1_t01i_auth_lost();
    let (class, _parsed, _handle, _tmp) = run_stub_scenario(&scenario, ClassifyContext::default());
    assert_eq!(class, EndClass::Auth);
}

#[test]
fn m1_t01j_denied_tool_exit_0_outranks_ok() {
    let scenario = scenario_m1_t01j_denied_tool_exit_0();
    // Even if artifact_valid were true, DENIED outranks OK per 06-adapters.md §3.2!
    let (class, parsed, handle, _tmp) = run_stub_scenario(
        &scenario,
        ClassifyContext {
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
        },
    );
    assert_eq!(handle.exit_code, Some(0));
    assert_eq!(class, EndClass::Denied);
    assert!(parsed
        .events
        .iter()
        .any(|e| matches!(e.kind, NormalEventKind::Tool { denied: true, .. })));
}

#[test]
fn m1_t01k_and_m1_t03a_preflight_refuses_api_key_and_missing_overflow() {
    let tmp = TempDir::new().unwrap();
    let scen_path = tmp.path().join("normal.json");
    scenario_normal_leg_with_write_and_ask(None)
        .write_to_path(&scen_path)
        .unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let leg = make_leg_spec(tmp.path(), "l-preflight");

    // 1. Parent env contains ANTHROPIC_API_KEY -> preflight refuses, no process spawned.
    let mut bad_parent = BTreeMap::new();
    bad_parent.insert(
        "ANTHROPIC_API_KEY".to_string(),
        "test-placeholder-value".to_string(),
    );

    let cfg_api = ClaudeAdapterConfig {
        binary_path: hx_stub_bin(),
        pinned_version: "2.1.358".to_string(),
        doctor_passed_version: Some("2.1.358".to_string()),
        overflow_attested_off: true,
        signed_in: true,
        clearance: Clearance::Private,
        parent_env_override: Some(bad_parent),
        extra_args: vec!["--scenario".into(), scen_path.to_string_lossy().into()],
        clock: clock.clone(),
        ..ClaudeAdapterConfig::default()
    };
    let adapter_api = ClaudeAdapter::new(cfg_api);
    let pf = adapter_api.preflight();
    assert!(!pf.ok);
    assert_eq!(pf.reason, Some(PreflightRefusalReason::ApiKeyPresent));
    assert!(pf.reason.unwrap().should_alert());
    // Detail names the variable, NEVER its secret value!
    assert_eq!(pf.detail.as_deref(), Some("ANTHROPIC_API_KEY"));
    assert!(adapter_api.start(&leg).is_err());
    assert!(!leg.raw_dir.join("stdout.jsonl").exists());

    // 2. Arbitrary case-insensitive APIKEY variant also caught.
    assert!(is_forbidden_api_key_var("my_custom_api_key"));
    assert!(is_forbidden_api_key_var("VendorApiKey"));
    assert!(is_forbidden_api_key_var("OPENAI_API_KEY"));
    assert!(is_forbidden_api_key_var("ANTHROPIC_AUTH_TOKEN"));
    assert!(!is_forbidden_api_key_var("PATH"));

    // 3. Missing overflow attestation -> refused with OverflowNotAttested + alert.
    let cfg_overflow = ClaudeAdapterConfig {
        binary_path: hx_stub_bin(),
        pinned_version: "2.1.358".to_string(),
        doctor_passed_version: Some("2.1.358".to_string()),
        overflow_attested_off: false,
        signed_in: true,
        parent_env_override: Some(BTreeMap::new()),
        extra_args: vec!["--scenario".into(), scen_path.to_string_lossy().into()],
        clock: clock.clone(),
        ..ClaudeAdapterConfig::default()
    };
    let adapter_overflow = ClaudeAdapter::new(cfg_overflow);
    let pf_ov = adapter_overflow.preflight();
    assert!(!pf_ov.ok);
    assert_eq!(
        pf_ov.reason,
        Some(PreflightRefusalReason::OverflowNotAttested)
    );
    assert!(pf_ov.reason.unwrap().should_alert());
    assert!(adapter_overflow.start(&leg).is_err());

    // 4. Repair both -> preflight passes!
    let cfg_ok = ClaudeAdapterConfig {
        binary_path: hx_stub_bin(),
        pinned_version: "2.1.358".to_string(),
        doctor_passed_version: Some("2.1.358".to_string()),
        overflow_attested_off: true,
        signed_in: true,
        clearance: Clearance::Private,
        parent_env_override: Some(BTreeMap::new()),
        extra_args: vec!["--scenario".into(), scen_path.to_string_lossy().into()],
        clock,
        ..ClaudeAdapterConfig::default()
    };
    let adapter_ok = ClaudeAdapter::new(cfg_ok);
    let pf_ok = adapter_ok.preflight();
    assert!(pf_ok.ok);
    assert_eq!(pf_ok.clearance, Some(Clearance::Private));
}

#[test]
fn m1_t01l_version_and_hash_mismatch_quarantines_adapter() {
    let tmp = TempDir::new().unwrap();
    let scen_path = tmp.path().join("drift.json");
    scenario_m1_t01l_version_mismatch()
        .write_to_path(&scen_path)
        .unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let adapter =
        build_claude_stub_adapter(hx_stub_bin(), &scen_path, None, "2.1.358", clock.clone());
    let leg = make_leg_spec(tmp.path(), "l-drift");

    let pf = adapter.preflight();
    assert!(!pf.ok);
    assert_eq!(pf.reason, Some(PreflightRefusalReason::VersionChanged));
    assert!(pf.reason.unwrap().should_quarantine());
    assert!(pf
        .detail
        .as_deref()
        .unwrap()
        .contains("tool_version_changed"));

    // Adapter is now quarantined on subsequent preflight!
    let pf2 = adapter.preflight();
    assert!(!pf2.ok);
    assert_eq!(pf2.reason, Some(PreflightRefusalReason::Quarantined));
    assert!(adapter.start(&leg).is_err());

    // SHA-256 mismatch also triggers VersionChanged + quarantine.
    let cfg_sha = ClaudeAdapterConfig {
        binary_path: hx_stub_bin(),
        pinned_version: "2.1.358".to_string(),
        pinned_sha256: Some(
            "0000000000000000000000000000000000000000000000000000000000000000".to_string(),
        ),
        doctor_passed_version: Some("2.1.358".to_string()),
        overflow_attested_off: true,
        signed_in: true,
        parent_env_override: Some(BTreeMap::new()),
        clock,
        ..ClaudeAdapterConfig::default()
    };
    let adapter_sha = ClaudeAdapter::new(cfg_sha);
    let pf_sha = adapter_sha.preflight();
    assert!(!pf_sha.ok);
    assert_eq!(pf_sha.reason, Some(PreflightRefusalReason::VersionChanged));
}

#[test]
fn m1_t02_stub_ignoring_sigterm_escalates_to_sigkill() {
    let tmp = TempDir::new().unwrap();
    let scen_path = tmp.path().join("ignore_sigterm.json");
    scenario_m1_t02_ignore_sigterm()
        .write_to_path(&scen_path)
        .unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let adapter = build_claude_stub_adapter(hx_stub_bin(), &scen_path, None, "2.1.358", clock);
    let leg = make_leg_spec(tmp.path(), "l-sigterm");

    let mut handle = adapter.start(&leg).unwrap();
    // Give hx-stub a brief moment to install SIG_IGN for SIGTERM.
    std::thread::sleep(Duration::from_millis(80));
    assert!(is_process_group_alive(handle.pgid));

    adapter.stop(&mut handle, StopReason::OwnerStop).unwrap();
    assert!(
        !is_process_group_alive(handle.pgid),
        "SIGKILL escalation must eliminate process group that ignored SIGTERM"
    );

    // Harness-initiated OwnerStop is NOT HUNG and NOT ERROR (`06-adapters.md` §3.2, `02` §10.2).
    let class = adapter
        .classify(&handle, &ClassifyContext::default())
        .unwrap();
    assert_eq!(class, EndClass::Ok);
}

#[test]
fn normal_leg_clone_file_write_and_ask_invocation() {
    let tmp = TempDir::new().unwrap();
    let leg = make_leg_spec(tmp.path(), "l-normal");

    // Place a mock executable `./ask` script in the clone that logs its invocation.
    let ask_script = leg.clone.join("ask");
    let ask_log = leg.clone.join("ask.log");
    fs::write(
        &ask_script,
        format!(
            "#!/bin/sh\necho \"$@\" >> \"{}\"\nexit 0\n",
            ask_log.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&ask_script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&ask_script, perms).unwrap();
    }

    let scen = scenario_normal_leg_with_write_and_ask(Some(StubAskStep {
        verb: "done".to_string(),
        args: vec!["--state".into(), "finished".into()],
        binary: None,
    }));
    let scen_path = tmp.path().join("normal.json");
    scen.write_to_path(&scen_path).unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let adapter = build_claude_stub_adapter(hx_stub_bin(), &scen_path, None, "2.1.358", clock);

    let mut handle = adapter.start(&leg).unwrap();
    assert!(adapter
        .wait_for_exit(&mut handle, Duration::from_secs(5))
        .unwrap());

    assert_eq!(
        fs::read_to_string(leg.clone.join("src/candidate.txt")).unwrap(),
        "optimized=true\n"
    );
    assert!(leg.clone.join("result.json").is_file());
    assert_eq!(
        fs::read_to_string(&ask_log).unwrap().trim(),
        "done --state finished"
    );

    let parsed = adapter.events(&handle).unwrap();
    assert!(parsed.to_jsonl().unwrap().contains("\"v\":1"));
    let class = adapter
        .classify(
            &handle,
            &ClassifyContext {
                artifact_valid: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(class, EndClass::Ok);
}

#[test]
fn d30_never_bare_and_strict_env_allow_list() {
    let cfg = ClaudeAdapterConfig::default();
    let start_args =
        ClaudeAdapter::build_start_args(&cfg, "Solve toy problem", "sonnet", "sess-123").unwrap();
    assert!(start_args.contains(&"-p".to_string()));
    assert!(start_args.contains(&"--output-format".to_string()));
    assert!(start_args.contains(&"stream-json".to_string()));
    assert!(start_args.contains(&"--verbose".to_string()));
    assert!(start_args.contains(&"--permission-mode".to_string()));
    assert!(start_args.contains(&"--permission-prompts".to_string()));
    assert!(start_args.contains(&"--disallowedTools".to_string()));
    assert!(!start_args.iter().any(|a| a.starts_with("--bare")));

    let resume_args = ClaudeAdapter::build_resume_args(&cfg, "sess-123", "Hand in result").unwrap();
    assert!(resume_args.contains(&"--resume".to_string()));
    assert!(!resume_args.iter().any(|a| a.starts_with("--bare")));

    assert!(ensure_no_bare_flag(&["--bare".to_string()]).is_err());

    // `hx-stub --bare` itself refuses with exit code 2.
    let out = Command::new(hx_stub_bin()).arg("--bare").output().unwrap();
    assert_eq!(out.status.code(), Some(2));

    // AllowListEnvBuilder refuses any API key injected via pack_env.
    let mut builder = AllowListEnvBuilder::from_config(&EnvConfig::default());
    builder.insert("ANTHROPIC_API_KEY", "test-placeholder-value");
    assert!(builder.build("claude").is_err());

    // Leg env contains retry watchdog & subagent cap, and no inherited secrets.
    let env = ClaudeAdapter::build_leg_env(&cfg, &BTreeMap::new()).unwrap();
    assert_eq!(
        env.get("CLAUDE_CODE_RETRY_WATCHDOG").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        env.get("CLAUDE_CODE_RETRY_WATCHDOG_MAX_USAGE_LIMIT_WAIT_MS")
            .map(String::as_str),
        Some("300000")
    );
    assert_eq!(
        env.get("CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS")
            .map(String::as_str),
        Some("1")
    );
}

#[test]
fn claude_stream_parsing_edge_cases_and_d31_rules() {
    let clock = TestClock::from_rfc3339("2027-01-10T14:00:00Z").unwrap(); // Sunday

    // 1. Quoted limit text in assistant prose is NOT a limit (`fixtures/README.md` §3.3).
    let raw_quoted = format!(
        "{}\n{}\n",
        json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "text",
                    "text": "The docs mention: You've hit your weekly limit · resets Mon 12:00am."
                }]
            }
        }),
        json!({"type": "result", "subtype": "success", "is_error": false})
    );
    let parsed_quoted = parse_claude_stream(&raw_quoted, "", Some(0), None, &clock);
    assert!(parsed_quoted.limit_events().is_empty());
    assert_eq!(
        classify_pure(&ClassifyInput {
            parsed: parsed_quoted,
            stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(150_000),
        }),
        EndClass::Ok
    );

    // 2. Malformed JSON line mid-stream is counted and skipped without crashing.
    let raw_malformed = format!(
        "not-json-at-all\n{}\n{{\"type\":\"unknown_future_event\"}}\n{}\n",
        json!({
            "type": "rate_limit_event",
            "rate_limit_info": {"status": "allowed", "utilization": 0.42, "resetsAt": 1799654400, "rateLimitType": "seven_day"}
        }),
        json!({"type": "result", "subtype": "success", "is_error": false})
    );
    let parsed_mal = parse_claude_stream(&raw_malformed, "", Some(0), None, &clock);
    assert_eq!(parsed_mal.malformed_lines, 1);
    assert_eq!(parsed_mal.unmapped_lines, 1);
    assert_eq!(parsed_mal.quota_samples.len(), 1);
    assert!((parsed_mal.quota_samples[0].used_fraction.unwrap() - 0.42).abs() < 1e-9);

    // 3. D31: Valid artifact + non-zero exit code + no denial -> OK!
    let raw_nonzero = format!(
        "{}\n",
        json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "result": "trailing warning"})
    );
    let parsed_nz = parse_claude_stream(&raw_nonzero, "", Some(1), None, &clock);
    assert_eq!(
        classify_pure(&ClassifyInput {
            parsed: parsed_nz,
            stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: true,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
        }),
        EndClass::Ok
    );

    // 4. D31: `subtype: "success"` + `is_error: true` without valid artifact -> NEVER Ok!
    let raw_trap = format!(
        "{}\n",
        json!({"type": "result", "subtype": "success", "is_error": true, "result": "something went wrong"})
    );
    let parsed_trap = parse_claude_stream(&raw_trap, "", Some(0), None, &clock);
    assert_eq!(
        classify_pure(&ClassifyInput {
            parsed: parsed_trap,
            stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
        }),
        EndClass::Error
    );

    // 5. SIGTERM exit code 143 without harness stop and no valid result -> Error, never Ok.
    let parsed_143 = parse_claude_stream("", "", Some(143), Some(15), &clock);
    assert_eq!(
        classify_pure(&ClassifyInput {
            parsed: parsed_143,
            stderr: String::new(),
            exit_code: Some(143),
            signal: Some(15),
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
        }),
        EndClass::Error
    );

    // 6. Wall-clock reset text parsing (`06-adapters.md` §3.1, §4.1):
    //    - Uses host local timezone when no explicit TZ is given
    //    - Joins space-separated `"3:45 pm"` / `"11:00 am"`
    //    - Honors explicit `UTC` / fixed-offset tokens.
    let now = clock.now(); // Sunday 2027-01-10 14:00:00Z
    let sess_reset_utc =
        parse_claude_limit_reset_text("You've hit your session limit · resets 3:45pm UTC", now)
            .unwrap();
    assert_eq!(
        sess_reset_utc,
        Utc.with_ymd_and_hms(2027, 1, 10, 15, 45, 0).unwrap()
    );
    let sess_reset_spaced =
        parse_claude_limit_reset_text("You've hit your session limit · resets 3:45 pm UTC", now)
            .unwrap();
    assert_eq!(sess_reset_spaced, sess_reset_utc);

    let week_reset_utc =
        parse_claude_limit_reset_text("You've hit your weekly limit · resets Mon 12:00am UTC", now)
            .unwrap();
    assert_eq!(
        week_reset_utc,
        Utc.with_ymd_and_hms(2027, 1, 11, 0, 0, 0).unwrap()
    );

    // Deterministic non-UTC timezone check (UTC-08:00): `now` is 06:00 local -> 3:45 pm local is 23:45Z.
    let pst = FixedOffset::west_opt(8 * 3600).unwrap();
    assert_eq!(
        parse_claude_limit_reset_text_in_tz(
            "You've hit your session limit · resets 3:45 pm",
            now,
            &pst
        ),
        Some(Utc.with_ymd_and_hms(2027, 1, 10, 23, 45, 0).unwrap())
    );
    assert_eq!(
        parse_claude_limit_reset_text_in_tz(
            "You've hit your session limit · resets 11:00 am",
            now,
            &pst
        ),
        Some(Utc.with_ymd_and_hms(2027, 1, 10, 19, 0, 0).unwrap())
    );

    // Default `parse_claude_limit_reset_text` uses host `Local` timezone.
    let local_reset =
        parse_claude_limit_reset_text("You've hit your session limit · resets 3:45pm", now)
            .unwrap();
    assert!(local_reset > now);
    assert_eq!(
        local_reset.with_timezone(&Local).time(),
        NaiveTime::from_hms_opt(15, 45, 0).unwrap()
    );

    // 7. Status-line JSON parser (`06-adapters.md` §4.2).
    let status_json = json!({
        "rate_limits": {
            "five_hour": {"used_percentage": 18.0, "resets_at": "2027-01-10T18:00:00Z"},
            "seven_day": {"used_percentage": 42.5, "resets_at": "2027-01-17T00:00:00Z"}
        }
    })
    .to_string();
    let rows = parse_claude_status_line(&status_json, now).unwrap();
    assert_eq!(rows.len(), 2);
    let week_row = rows.iter().find(|r| r.window == "week").unwrap();
    assert!((week_row.used_fraction.unwrap() - 0.425).abs() < 1e-9);
    assert_eq!(week_row.source, "status line");

    // 8. Normalised stream stamps harness time (`clock.now()`), never vendor time, and `v=1`, `n=1..`.
    let raw_with_vendor_ts = format!(
        "{}\n{}\n",
        json!({
            "type": "assistant",
            "timestamp": "1999-01-01T00:00:00Z",
            "message": {
                "content": [{"type": "text", "text": "hello"}],
                "usage": {"input_tokens": 100, "output_tokens": 20}
            }
        }),
        json!({"type": "result", "subtype": "success", "is_error": false})
    );
    let parsed_ts = parse_claude_stream(&raw_with_vendor_ts, "", Some(0), None, &clock);
    assert_eq!(parsed_ts.events.len(), 3);
    for (idx, ev) in parsed_ts.events.iter().enumerate() {
        assert_eq!(ev.v, 1);
        assert_eq!(ev.n, (idx + 1) as u64);
        assert_eq!(ev.ts, now);
    }

    // 9. Bare 429 with undecided probe -> cautious QUOTA(None).
    let raw_bare = format!(
        "{}\n",
        json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "result": "RESOURCE_EXHAUSTED (code 429)"})
    );
    let parsed_bare = parse_claude_stream(&raw_bare, "", Some(1), None, &clock);
    assert_eq!(
        classify_pure(&ClassifyInput {
            parsed: parsed_bare.clone(),
            stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: Some(150_000),
        }),
        EndClass::Quota(None)
    );
    // Same bare 429 with quota left and small context -> Throttle.
    assert_eq!(
        classify_pure(&ClassifyInput {
            parsed: parsed_bare,
            stderr: String::new(),
            exit_code: Some(1),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: Some(vec![QuotaProbeRow {
                provider: "claude".into(),
                window: "week".into(),
                used_fraction: Some(0.30),
                resets_at: Some(now + chrono::Duration::days(4)),
                window_duration_secs: None,
                source: "status line".into(),
                observed_at: now,
            }]),
            context_limit_tokens: Some(150_000),
        }),
        EndClass::Throttle
    );
}

#[test]
fn structured_api_retry_resets_at_is_preserved_over_trailing_wall_clock_text() {
    // Sunday 2027-01-10 14:00:00Z:
    // - Structured `system/api_retry` carries exact Unix epoch 2027-01-11T08:00:00Z (e.g. Mon 12:00am PST).
    // - Trailing `result` text says "Mon 12:00am" (which parses in UTC as 2027-01-11T00:00:00Z).
    // `classify_pure` MUST preserve the authoritative structured Unix timestamp (08:00Z).
    let clock = TestClock::from_rfc3339("2027-01-10T14:00:00Z").unwrap();
    let authoritative_reset = Utc.with_ymd_and_hms(2027, 1, 11, 8, 0, 0).unwrap();

    let raw = format!(
        "{}\n{}\n",
        json!({
            "type": "system",
            "subtype": "api_retry",
            "error": "rate_limit",
            "usage_limit": {
                "resets_at": authoritative_reset.timestamp(),
                "rate_limit_type": "seven_day"
            }
        }),
        json!({
            "type": "result",
            "subtype": "success",
            "is_error": true,
            "result": "You've hit your weekly limit · resets Mon 12:00am"
        })
    );

    let parsed = parse_claude_stream(&raw, "", Some(0), None, &clock);
    assert_eq!(parsed.limit_events().len(), 2);

    let class = classify_pure(&ClassifyInput {
        parsed,
        stderr: String::new(),
        exit_code: Some(0),
        signal: None,
        stopped_by_harness: None,
        artifact_valid: false,
        parked_waiting: false,
        quota_probe: None,
        context_limit_tokens: Some(150_000),
    });
    assert_eq!(class, EndClass::Quota(Some(authoritative_reset)));
}

#[test]
fn structured_resets_at_wins_even_after_earlier_wall_clock_text_and_prefers_latest_structured() {
    let clock = TestClock::from_rfc3339("2027-01-10T14:00:00Z").unwrap();
    let five_hour_reset = Utc.with_ymd_and_hms(2027, 1, 10, 18, 0, 0).unwrap();
    let weekly_reset = Utc.with_ymd_and_hms(2027, 1, 15, 8, 0, 0).unwrap();

    // Wall-clock text appears in stderr AND structured `system/api_retry` (5h & 7d) appear in stdout.
    let raw_stdout = format!(
        "{}\n{}\n",
        json!({
            "type": "system",
            "subtype": "api_retry",
            "error": "rate_limit",
            "usage_limit": {
                "resets_at": five_hour_reset.timestamp(),
                "rate_limit_type": "five_hour"
            }
        }),
        json!({
            "type": "system",
            "subtype": "api_retry",
            "error": "rate_limit",
            "usage_limit": {
                "resets_at": weekly_reset.timestamp(),
                "rate_limit_type": "seven_day"
            }
        })
    );
    let raw_stderr = "You've hit your session limit · resets 3:45 pm UTC\n";
    let parsed = parse_claude_stream(&raw_stdout, raw_stderr, Some(1), None, &clock);
    let class = classify_pure(&ClassifyInput {
        parsed,
        stderr: raw_stderr.to_string(),
        exit_code: Some(1),
        signal: None,
        stopped_by_harness: None,
        artifact_valid: false,
        parked_waiting: false,
        quota_probe: None,
        context_limit_tokens: Some(150_000),
    });
    assert_eq!(class, EndClass::Quota(Some(weekly_reset)));
}

#[test]
fn claude_subtype_error_without_is_error_true_classifies_as_error_not_no_artifact() {
    let clock = TestClock::from_rfc3339("2027-01-10T14:00:00Z").unwrap();
    for raw in [
        format!(
            "{}\n",
            json!({"type": "result", "subtype": "error_max_turns"})
        ),
        format!(
            "{}\n",
            json!({"type": "result", "subtype": "error_during_execution", "is_error": false})
        ),
    ] {
        let parsed = parse_claude_stream(&raw, "", Some(0), None, &clock);
        let end_ev = parsed
            .events
            .iter()
            .rev()
            .find(|e| matches!(e.kind, NormalEventKind::End { .. }))
            .expect("must emit End event");
        assert!(matches!(
            end_ev.kind,
            NormalEventKind::End { is_error: true, .. }
        ));
        let cls = classify_pure(&ClassifyInput {
            parsed,
            stderr: String::new(),
            exit_code: Some(0),
            signal: None,
            stopped_by_harness: None,
            artifact_valid: false,
            parked_waiting: false,
            quota_probe: None,
            context_limit_tokens: None,
        });
        assert_eq!(cls, EndClass::Error);
    }
}

#[test]
fn claude_stop_captures_real_signal_and_emits_synthetic_end_event() {
    let tmp = TempDir::new().unwrap();
    let hang_path = tmp.path().join("hang.json");
    scenario_m1_t01f_silent_hang()
        .write_to_path(&hang_path)
        .unwrap();
    let sigkill_path = tmp.path().join("sigkill.json");
    scenario_m1_t02_ignore_sigterm()
        .write_to_path(&sigkill_path)
        .unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());

    // 1. SIGTERM termination captures signal=15 on handle and emits synthetic End event.
    let adapter =
        build_claude_stub_adapter(hx_stub_bin(), &hang_path, None, "2.1.358", clock.clone());
    let leg = make_leg_spec(tmp.path(), "stop-sigterm");
    let mut handle = adapter.start(&leg).unwrap();
    adapter.stop(&mut handle, StopReason::Hung).unwrap();
    assert_eq!(
        handle.signal,
        Some(15),
        "stop() must preserve SIGTERM status"
    );
    let parsed = adapter.events(&handle).unwrap();
    assert!(
        parsed.events.iter().any(|e| matches!(
            e.kind,
            NormalEventKind::End {
                signal: Some(15),
                ..
            }
        )),
        "synthetic End event must carry captured signal"
    );

    // 2. SIGTERM-ignoring process escalates to SIGKILL and captures signal=9!
    let adapter_kill =
        build_claude_stub_adapter(hx_stub_bin(), &sigkill_path, None, "2.1.358", clock);
    let leg2 = make_leg_spec(tmp.path(), "stop-sigkill");
    let mut handle2 = adapter_kill.start(&leg2).unwrap();
    std::thread::sleep(Duration::from_millis(80));
    adapter_kill
        .stop(&mut handle2, StopReason::OwnerStop)
        .unwrap();
    assert_eq!(
        handle2.signal,
        Some(9),
        "stop() must preserve SIGKILL status"
    );
}

#[test]
fn claude_resume_preserves_pack_env_and_numbers_audit_files_without_truncating() {
    let tmp = TempDir::new().unwrap();
    let first_path = tmp.path().join("first.json");
    let resume_path = tmp.path().join("resume.json");
    scenario_m1_t01e_clean_exit_no_artifact()
        .write_to_path(&first_path)
        .unwrap();
    scenario_normal_leg_with_write_and_ask(None)
        .write_to_path(&resume_path)
        .unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let adapter = build_claude_stub_adapter(
        hx_stub_bin(),
        &first_path,
        Some(&resume_path),
        "2.1.358",
        clock,
    );

    let mut leg = make_leg_spec(tmp.path(), "claude-res-seq");
    leg.pack_env
        .insert("HX_PACK_BUILD_FLAG".to_string(), "fast-opt".to_string());

    let mut h1 = adapter.start(&leg).unwrap();
    assert_eq!(
        h1.pack_env.get("HX_PACK_BUILD_FLAG").map(String::as_str),
        Some("fast-opt")
    );
    assert!(adapter
        .wait_for_exit(&mut h1, Duration::from_secs(5))
        .unwrap());

    let mut r1 = adapter.resume(&h1, "first resume").unwrap();
    assert!(adapter
        .wait_for_exit(&mut r1, Duration::from_secs(5))
        .unwrap());
    assert_eq!(
        r1.raw_stdout.file_name().and_then(|n| n.to_str()),
        Some("resume_1_stdout.jsonl")
    );
    assert_eq!(
        r1.raw_stderr.file_name().and_then(|n| n.to_str()),
        Some("resume_1_stderr.txt")
    );
    assert_eq!(
        r1.pack_env.get("HX_PACK_BUILD_FLAG").map(String::as_str),
        Some("fast-opt")
    );
    let r1_content = fs::read_to_string(&r1.raw_stdout).unwrap();
    assert!(!r1_content.is_empty());

    let mut r2 = adapter.resume(&r1, "second resume").unwrap();
    assert!(adapter
        .wait_for_exit(&mut r2, Duration::from_secs(5))
        .unwrap());
    assert_eq!(
        r2.raw_stdout.file_name().and_then(|n| n.to_str()),
        Some("resume_2_stdout.jsonl")
    );
    assert_eq!(
        r2.raw_stderr.file_name().and_then(|n| n.to_str()),
        Some("resume_2_stderr.txt")
    );
    assert_eq!(
        r2.pack_env.get("HX_PACK_BUILD_FLAG").map(String::as_str),
        Some("fast-opt")
    );
    // Earlier resume audit file MUST remain intact and untruncated!
    assert_eq!(fs::read_to_string(&r1.raw_stdout).unwrap(), r1_content);
}

#[cfg(unix)]
#[test]
fn claude_version_and_quota_probe_enforce_bounded_timeout() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let slow_bin = tmp.path().join("slow_claude.sh");
    fs::write(&slow_bin, "#!/bin/sh\nsleep 30\n").unwrap();
    let mut perms = fs::metadata(&slow_bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&slow_bin, perms).unwrap();

    let clock = Arc::new(TestClock::from_rfc3339("2027-01-10T12:00:00Z").unwrap());
    let adapter = ClaudeAdapter::new(ClaudeAdapterConfig {
        binary_path: slow_bin,
        pinned_version: "2.1.358".to_string(),
        doctor_passed_version: Some("2.1.358".to_string()),
        overflow_attested_off: true,
        signed_in: true,
        stop_grace_ms: 50,
        quota_probe_mode: QuotaProbeMode::SubprocessArgs(vec!["--quota-probe".to_string()]),
        clock,
        ..ClaudeAdapterConfig::default()
    });
    adapter.set_probe_timeout(Duration::from_millis(200));

    let t0 = std::time::Instant::now();
    let pf = adapter.preflight();
    assert!(!pf.ok);
    assert_eq!(pf.reason, Some(PreflightRefusalReason::BinaryMissing));
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "--version probe must time out quickly, took {:?}",
        t0.elapsed()
    );

    let t1 = std::time::Instant::now();
    let err = adapter.probe_quota().unwrap_err();
    assert!(err.to_string().contains("timed out"));
    assert!(
        t1.elapsed() < Duration::from_secs(3),
        "quota probe must time out quickly, took {:?}",
        t1.elapsed()
    );
}
