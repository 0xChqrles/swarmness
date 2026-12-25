//! Tests for offline `hx doctor` (D-01..D-18) and `hx attest` (M0-11).

use chrono::{Duration as ChronoDuration, Utc};
use hx_bench::doctor::{
    check_d18_leg_env, format_doctor_report, run_doctor, AttestStore, AttestSubject, CheckedBy,
    DoctorAnswer, DoctorConfig, Provider, DOCTOR_ITEMS,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::str::FromStr;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[test]
fn doctor_registry_covers_d01_through_d25() {
    assert_eq!(DOCTOR_ITEMS.len(), 25);
    for idx in 1..=25 {
        let expected_id = format!("D-{idx:02}");
        assert_eq!(DOCTOR_ITEMS[idx - 1].id, expected_id);
    }
    // D-14 (M2) and D-19..D-25 (M5/M6) do not block M1; D-01..D-13 and D-15..D-18 do.
    for item in DOCTOR_ITEMS {
        let non_blocking = matches!(
            item.id,
            "D-14" | "D-19" | "D-20" | "D-21" | "D-22" | "D-23" | "D-24" | "D-25"
        );
        if non_blocking {
            assert!(!item.blocking_m1, "{} must not block M1", item.id);
        } else {
            assert!(item.blocking_m1, "{} must block M1", item.id);
        }
    }
}

#[test]
fn m0_11_offline_missing_tools_reports_all_unknown_exit_1_zero_model_calls() {
    let default_cfg = DoctorConfig::default();
    assert!(
        !default_cfg.allow_live,
        "allow_live MUST default to false (AGENTS.md)"
    );

    let mut host_env = BTreeMap::new();
    host_env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
    host_env.insert("HOME".to_string(), "/tmp/worker".to_string());
    host_env.insert("ANTHROPIC_API_KEY".to_string(), "sk-ant-dummy".to_string());
    host_env.insert("OPENAI_API_KEY".to_string(), "sk-proj-dummy".to_string());
    host_env.insert("GEMINI_API_KEY".to_string(), "AIza-dummy".to_string());

    let cfg = DoctorConfig {
        allow_live: false,
        tool_bins: BTreeMap::new(),
        search_paths: Vec::new(), // Simulates all tools missing!
        host_env,
        extra_leg_env: BTreeMap::new(),
        filter_tool: None,
        filter_item: None,
    };

    let attestations = AttestStore::new();
    let report = run_doctor(&cfg, &attestations);

    assert!(!report.allow_live);
    assert_eq!(report.model_calls_made, 0);
    assert_eq!(report.exit_code, 1);
    assert!(report.tool_versions.values().all(Option::is_none));

    // Every item D-01..D-25 appears and reports `unknown` with a non-empty reason.
    let seen_items: BTreeSet<&str> = report.records.iter().map(|r| r.item.as_str()).collect();
    assert_eq!(seen_items.len(), 25);
    for rec in &report.records {
        assert_eq!(
            rec.answer,
            DoctorAnswer::Unknown,
            "expected Unknown for {} ({}), got {:?}",
            rec.item,
            rec.tool,
            rec.answer
        );
        assert!(
            rec.value.as_deref().is_some_and(|v| !v.is_empty()),
            "missing reason for {} ({})",
            rec.item,
            rec.tool
        );
    }

    let formatted = format_doctor_report(&report);
    assert!(formatted.contains("D-01"));
    assert!(formatted.contains("D-18"));
    assert!(formatted.contains("unknown"));
}

#[test]
fn d18_strips_all_api_keys_and_refuses_injected_api_key() {
    let mut host_env = BTreeMap::new();
    host_env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
    host_env.insert("HOME".to_string(), "/tmp/worker".to_string());
    host_env.insert("ANTHROPIC_API_KEY".to_string(), "test-val".to_string());
    host_env.insert("OPENAI_API_KEY".to_string(), "test-val".to_string());
    host_env.insert("GEMINI_API_KEY".to_string(), "test-val".to_string());
    host_env.insert("GOOGLE_API_KEY".to_string(), "test-val".to_string());
    host_env.insert("CUSTOM_VENDOR_APIKEY".to_string(), "test-val".to_string());

    let extra = BTreeMap::new();
    let (leg_env, stripped) = check_d18_leg_env(&host_env, &extra).expect("clean leg env");
    assert_eq!(stripped.len(), 5);
    assert!(!leg_env.contains_key("ANTHROPIC_API_KEY"));
    assert!(!leg_env.contains_key("OPENAI_API_KEY"));
    assert!(!leg_env.contains_key("GEMINI_API_KEY"));
    assert!(!leg_env.contains_key("GOOGLE_API_KEY"));
    assert!(!leg_env.contains_key("CUSTOM_VENDOR_APIKEY"));
    assert_eq!(leg_env.get("HOME").map(String::as_str), Some("/tmp/worker"));

    // Injecting an API key via extra_leg_env MUST fail D-18 with `no`!
    let mut bad_extra = BTreeMap::new();
    bad_extra.insert("ANTHROPIC_API_KEY".to_string(), "leaked".to_string());
    assert!(check_d18_leg_env(&host_env, &bad_extra).is_err());

    let cfg = DoctorConfig {
        allow_live: false,
        tool_bins: BTreeMap::new(),
        search_paths: Vec::new(),
        host_env,
        extra_leg_env: bad_extra,
        filter_tool: Some(Provider::Claude),
        filter_item: Some("D-18".to_string()),
    };
    let report = run_doctor(&cfg, &AttestStore::new());
    assert_eq!(report.records.len(), 1);
    assert_eq!(report.records[0].answer, DoctorAnswer::No);
    assert_eq!(report.exit_code, 1);
    assert_eq!(report.model_calls_made, 0);
}

#[test]
fn doctor_discovers_stub_binary_version_and_passes_d18_offline() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();

    for (name, ver) in [
        ("claude", "claude 2.1.358"),
        ("codex", "codex 0.177.4"),
        ("agy", "agy 1.6.3"),
    ] {
        let p = bin_dir.join(name);
        fs::write(&p, format!("#!/bin/sh\necho '{ver}'\n")).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut host_env = BTreeMap::new();
    host_env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
    host_env.insert(
        "ANTHROPIC_API_KEY".to_string(),
        "should-be-stripped".to_string(),
    );

    let cfg = DoctorConfig {
        allow_live: false,
        tool_bins: BTreeMap::new(),
        search_paths: vec![bin_dir],
        host_env,
        extra_leg_env: BTreeMap::new(),
        filter_tool: None,
        filter_item: Some("D-18".to_string()),
    };
    let report = run_doctor(&cfg, &AttestStore::new());
    assert_eq!(report.model_calls_made, 0);
    assert_eq!(report.exit_code, 0);
    assert_eq!(
        report.tool_versions[&Provider::Claude].as_deref(),
        Some("claude 2.1.358")
    );
    assert_eq!(
        report.tool_versions[&Provider::Codex].as_deref(),
        Some("codex 0.177.4")
    );
    assert_eq!(
        report.tool_versions[&Provider::Agy].as_deref(),
        Some("agy 1.6.3")
    );
    assert_eq!(report.records.len(), 3);
    assert!(report.records.iter().all(|r| r.answer == DoctorAnswer::Yes));
}

#[test]
fn attest_validation_persistence_formatting_and_d01_d02_checks() {
    let tmp = tempfile::tempdir().unwrap();
    let store_path = tmp.path().join("attest.json");
    let now = Utc::now();

    // Parsing providers & subjects rejects unknown inputs.
    assert!(Provider::from_str("unknown").is_err());
    assert!(AttestSubject::from_str("unknown_subject").is_err());

    let mut store = AttestStore::new();

    // Rejects invalid values, emails, and secret-like strings.
    assert!(store
        .record(
            Provider::Claude,
            AttestSubject::Overflow,
            "maybe",
            None,
            now
        )
        .is_err());
    assert!(store
        .record(
            Provider::Claude,
            AttestSubject::PlanTier,
            "owner@example.com",
            None,
            now
        )
        .is_err());
    assert!(store
        .record(
            Provider::Claude,
            AttestSubject::PlanTier,
            "max",
            Some("sk-ant-secret".to_string()),
            now
        )
        .is_err());

    // Record valid attestations for all 6 subjects.
    store
        .record(
            Provider::Claude,
            AttestSubject::PlanTier,
            "max20",
            None,
            now - ChronoDuration::hours(2),
        )
        .unwrap();
    store
        .record(
            Provider::Claude,
            AttestSubject::AccountVerified,
            "yes",
            None,
            now,
        )
        .unwrap();
    store
        .record(
            Provider::Claude,
            AttestSubject::TrainingSwitch,
            "off",
            None,
            now,
        )
        .unwrap();
    store
        .record(Provider::Claude, AttestSubject::Overflow, "off", None, now)
        .unwrap();
    store
        .record(
            Provider::Claude,
            AttestSubject::ApiCredits,
            "none",
            None,
            now,
        )
        .unwrap();
    store
        .record(
            Provider::Claude,
            AttestSubject::Clearance,
            "private",
            None,
            now,
        )
        .unwrap();

    // Codex with overflow=on -> D-02 MUST answer No!
    store
        .record(Provider::Codex, AttestSubject::PlanTier, "pro", None, now)
        .unwrap();
    store
        .record(
            Provider::Codex,
            AttestSubject::TrainingSwitch,
            "off",
            None,
            now,
        )
        .unwrap();
    store
        .record(Provider::Codex, AttestSubject::Overflow, "on", None, now)
        .unwrap();

    // Persist and reload cleanly.
    store.save(&store_path).unwrap();
    let loaded = AttestStore::load(&store_path).unwrap();
    assert_eq!(loaded.list().len(), 9);
    let table = loaded.format_table(now);
    assert!(table.contains("claude"));
    assert!(table.contains("plan_tier"));
    assert!(table.contains("2h"));

    // Run doctor filtered to D-01 and D-02.
    let cfg_d01 = DoctorConfig {
        allow_live: false,
        tool_bins: BTreeMap::new(),
        search_paths: Vec::new(),
        host_env: BTreeMap::new(),
        extra_leg_env: BTreeMap::new(),
        filter_tool: None,
        filter_item: Some("D-01".to_string()),
    };
    let rep_d01 = run_doctor(&cfg_d01, &loaded);
    let by_tool_d01: BTreeMap<Provider, DoctorAnswer> = rep_d01
        .records
        .iter()
        .map(|r| {
            assert_eq!(r.checked_by, CheckedBy::Owner);
            (r.tool, r.answer)
        })
        .collect();
    assert_eq!(by_tool_d01[&Provider::Claude], DoctorAnswer::Yes);
    assert_eq!(by_tool_d01[&Provider::Codex], DoctorAnswer::Yes);
    assert_eq!(by_tool_d01[&Provider::Agy], DoctorAnswer::Unknown);

    let cfg_d02 = DoctorConfig {
        filter_item: Some("D-02".to_string()),
        ..cfg_d01
    };
    let rep_d02 = run_doctor(&cfg_d02, &loaded);
    let by_tool_d02: BTreeMap<Provider, DoctorAnswer> =
        rep_d02.records.iter().map(|r| (r.tool, r.answer)).collect();
    assert_eq!(by_tool_d02[&Provider::Claude], DoctorAnswer::Yes);
    assert_eq!(by_tool_d02[&Provider::Codex], DoctorAnswer::No);
    assert_eq!(by_tool_d02[&Provider::Agy], DoctorAnswer::Unknown);
    assert_eq!(rep_d02.exit_code, 1);
}
