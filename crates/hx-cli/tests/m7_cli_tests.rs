//! M7 Wave 2 CLI integration tests for `hx slot`, `hx route`, `hx fleet`, `hx service`,
//! and strategist `route` proposals (`hx proposal list` / `hx proposal accept`).

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use chrono::{Duration, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;

use hx_bench::supervisor::SupervisorLock;
use hx_core::{
    record_charter, set_strategist_enabled, set_strategist_mode, stage_or_file_proposal, Ledger,
    ProposalOutcome, ProposalRequest, RouteDecision, RouteDecisionMode, RouteFallback,
    StrategistMode,
};

fn hx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hx"))
}

fn run_hx(args: &[&str]) -> Output {
    Command::new(hx_bin())
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("spawn hx")
}

fn stdout_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn attest_slot(ledger: &mut Ledger, slot_id: &str, clearance: &str) {
    for (subject, value) in [
        ("overflow", "off"),
        ("training_switch", "off"),
        ("clearance", clearance),
    ] {
        ledger
            .append(
                "attest.recorded",
                "owner",
                json!({
                    "provider": slot_id,
                    "subject": subject,
                    "value": value,
                    "note": "m7 cli test attestation",
                }),
            )
            .expect("append attest.recorded");
    }
}

fn record_quota_sample(
    ledger: &mut Ledger,
    provider: &str,
    window: &str,
    used: f64,
    resets_at: Option<String>,
) {
    ledger
        .append(
            "quota.sampled",
            "supervisor",
            json!({
                "provider": provider,
                "window": window,
                "used": used,
                "resets_at": resets_at,
                "source": "probe",
                "usable_for_planning": true,
            }),
        )
        .expect("append quota.sampled");
}

const SAMPLE_CHARTER: &str = r#"
[goal]
statement = "Improve latency on benchmark kernel."
horizon = "2027-06-01T00:00:00Z"
class = "private"

[done]
text = "Cut median latency by 15%."

[budget]
quota_share = { claude = 0.5, codex = 0.5 }
owner_minutes_per_week = 30
money = 0

[forbidden]
types = ["direct_message"]
extra = []

[[limit]]
text = "Exact output match required."
"#;

#[test]
fn hx_slot_lifecycle_plain_json_validation_and_lock() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();

    // 1. Default fallback slots before any explicit slot is added (read-only, zero writes).
    let init_list = run_hx(&["--home", home_s, "--json", "slot", "list"]);
    assert_eq!(
        init_list.status.code(),
        Some(0),
        "{}",
        stderr_str(&init_list)
    );
    let defaults: Vec<Value> = serde_json::from_str(&stdout_str(&init_list)).unwrap();
    assert_eq!(defaults.len(), 3);
    assert_eq!(defaults[0]["slot_id"], "agy:default");
    assert_eq!(defaults[1]["slot_id"], "claude:default");
    assert_eq!(defaults[2]["slot_id"], "codex:default");
    assert!(
        !home.exists(),
        "read-only slot list must not create home dir"
    );

    // 2. Add two explicit slots (plain + --json) with full options.
    let add_c1 = run_hx(&[
        "--home",
        home_s,
        "slot",
        "add",
        "claude:1",
        "--vendor",
        "claude",
        "--model",
        "claude-opus-4-6",
        "--share",
        "70",
        "--max-concurrent",
        "2",
        "--profile-dir",
        "/opt/profiles/claude-1",
    ]);
    assert_eq!(add_c1.status.code(), Some(0), "{}", stderr_str(&add_c1));
    let add_c1_out = stdout_str(&add_c1);
    assert!(add_c1_out.contains("claude:1"));
    assert!(add_c1_out.contains("share=70.0%"));
    assert!(add_c1_out.contains("max_concurrent=2"));

    let add_x1 = run_hx(&[
        "--home",
        home_s,
        "--json",
        "slot",
        "add",
        "codex:1",
        "--vendor",
        "codex",
        "--model",
        "gpt-5.4",
        "--share",
        "60",
        "--disabled",
    ]);
    assert_eq!(add_x1.status.code(), Some(0), "{}", stderr_str(&add_x1));
    let add_x1_json: Value = serde_json::from_str(&stdout_str(&add_x1)).unwrap();
    assert_eq!(add_x1_json["slot"]["slot_id"], "codex:1");
    assert_eq!(add_x1_json["slot"]["vendor"], "codex");
    assert_eq!(add_x1_json["slot"]["family"], "gpt");
    assert_eq!(add_x1_json["slot"]["model"], "gpt-5.4");
    assert_eq!(add_x1_json["slot"]["share_pct"], 60.0);
    assert_eq!(add_x1_json["slot"]["enabled"], false);
    assert_eq!(add_x1_json["slot"]["max_concurrent"], 1);

    // 3. List configured slots (plain + --json).
    let list_plain = run_hx(&["--home", home_s, "slot", "list"]);
    assert_eq!(list_plain.status.code(), Some(0));
    let list_plain_s = stdout_str(&list_plain);
    assert!(list_plain_s.contains("claude:1"));
    assert!(list_plain_s.contains("vendor=claude"));
    assert!(list_plain_s.contains("family=claude"));
    assert!(list_plain_s.contains("model=claude-opus-4-6"));
    assert!(list_plain_s.contains("profile_dir=/opt/profiles/claude-1"));
    assert!(list_plain_s.contains("codex:1"));
    assert!(list_plain_s.contains("enabled=false"));

    let list_json = run_hx(&["--home", home_s, "--json", "slot", "list"]);
    assert_eq!(list_json.status.code(), Some(0));
    let listed: Vec<Value> = serde_json::from_str(&stdout_str(&list_json)).unwrap();
    assert_eq!(listed.len(), 2);

    // 4. Update share_pct + reject invalid share_pct with exit 2!
    let share_ok = run_hx(&[
        "--home", home_s, "--json", "slot", "share", "claude:1", "45.5",
    ]);
    assert_eq!(share_ok.status.code(), Some(0), "{}", stderr_str(&share_ok));
    let share_val: Value = serde_json::from_str(&stdout_str(&share_ok)).unwrap();
    assert_eq!(share_val["share_pct"], 45.5);

    for bad_pct in ["-5", "101", "NaN", "inf"] {
        let bad = run_hx(&["--home", home_s, "slot", "share", "claude:1", bad_pct]);
        assert_eq!(
            bad.status.code(),
            Some(2),
            "expected exit 2 for share_pct={bad_pct}, got {:?} stderr={}",
            bad.status.code(),
            stderr_str(&bad)
        );
    }

    // Secret pattern in model rejected with exit 2 (D30/D65).
    let secret_slot = run_hx(&[
        "--home",
        home_s,
        "slot",
        "add",
        "claude:bad",
        "--vendor",
        "claude",
        "--model",
        "sk-ant-api03-secretvalue123456",
    ]);
    assert_eq!(secret_slot.status.code(), Some(2));

    // 5. Enable / disable / remove.
    let en = run_hx(&["--home", home_s, "--json", "slot", "enable", "codex:1"]);
    assert_eq!(en.status.code(), Some(0), "{}", stderr_str(&en));
    assert_eq!(
        serde_json::from_str::<Value>(&stdout_str(&en)).unwrap()["enabled"],
        true
    );

    let dis = run_hx(&["--home", home_s, "slot", "disable", "claude:1"]);
    assert_eq!(dis.status.code(), Some(0), "{}", stderr_str(&dis));
    assert!(stdout_str(&dis).contains("disabled"));

    // Verify lock behavior: read-only list succeeds (0) while writes exit 3.
    {
        let _lock = SupervisorLock::acquire(&home).expect("acquire supervisor lock");
        let ro = run_hx(&["--home", home_s, "slot", "list"]);
        assert_eq!(ro.status.code(), Some(0));

        let locked_w = run_hx(&["--home", home_s, "slot", "enable", "claude:1"]);
        assert_eq!(locked_w.status.code(), Some(3));
    }

    let rem = run_hx(&["--home", home_s, "--json", "slot", "remove", "codex:1"]);
    assert_eq!(rem.status.code(), Some(0), "{}", stderr_str(&rem));
    assert_eq!(
        serde_json::from_str::<Value>(&stdout_str(&rem)).unwrap()["removed"],
        true
    );

    // Removing an already removed/unknown slot exits 1 (NotFound).
    let rem_missing = run_hx(&["--home", home_s, "slot", "remove", "codex:1"]);
    assert_eq!(rem_missing.status.code(), Some(1));

    let final_list = run_hx(&["--home", home_s, "--json", "slot", "list"]);
    let final_slots: Vec<Value> = serde_json::from_str(&stdout_str(&final_list)).unwrap();
    assert_eq!(final_slots.len(), 1);
    assert_eq!(final_slots[0]["slot_id"], "claude:1");
    assert_eq!(final_slots[0]["share_pct"], 45.5);
    assert_eq!(final_slots[0]["enabled"], false);
}

#[test]
fn hx_route_autobalance_expiring_window_explicit_override_and_d62_unsteered() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();

    // Add two attested slots with 80% share each.
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "slot",
            "add",
            "claude:1",
            "--vendor",
            "claude",
            "--model",
            "claude-opus-4-6",
            "--share",
            "80",
        ])
        .status
        .code(),
        Some(0)
    );
    assert_eq!(
        run_hx(&[
            "--home", home_s, "slot", "add", "codex:1", "--vendor", "codex", "--model", "gpt-5.4",
            "--share", "80",
        ])
        .status
        .code(),
        Some(0)
    );

    // Before attestations: explain returns NoEligibleSlot with overflow_not_attested_off.
    let unattested = run_hx(&[
        "--home", home_s, "--json", "route", "explain", "--kind", "build",
    ]);
    assert_eq!(unattested.status.code(), Some(0));
    let d0: RouteDecision = serde_json::from_str(&stdout_str(&unattested)).unwrap();
    assert_eq!(d0.mode, RouteDecisionMode::NoEligibleSlot);
    assert!(d0.selected_slot.is_none());

    // Attest both slots for private clearance + overflow off, and seed quota:
    // claude:1 has 60% used (low headroom), codex:1 has 10% used (high headroom).
    let now = Utc::now();
    {
        let mut ledger = Ledger::open(&home).unwrap();
        attest_slot(&mut ledger, "claude:1", "private");
        attest_slot(&mut ledger, "codex:1", "private");
        record_quota_sample(
            &mut ledger,
            "claude:1",
            "7d",
            0.60,
            Some((now + Duration::days(5)).to_rfc3339()),
        );
        record_quota_sample(
            &mut ledger,
            "codex:1",
            "7d",
            0.10,
            Some((now + Duration::days(5)).to_rfc3339()),
        );
    }

    // 1. Auto-balance picks higher-headroom slot (`codex:1`).
    let explain_headroom = run_hx(&[
        "--home", home_s, "--json", "route", "explain", "--kind", "build", "--class", "private",
    ]);
    assert_eq!(explain_headroom.status.code(), Some(0));
    let d1: RouteDecision = serde_json::from_str(&stdout_str(&explain_headroom)).unwrap();
    assert_eq!(d1.mode, RouteDecisionMode::UsageAutoBalance);
    assert_eq!(d1.selected_slot.as_deref(), Some("codex:1"));
    assert_eq!(d1.candidates.len(), 2);

    // 2. Expiring window urgency: when both slots have equal headroom (used=0.20),
    // the slot whose reset window expires sooner (`claude:1`, 2h left vs 6d left) wins!
    {
        let mut ledger = Ledger::open(&home).unwrap();
        record_quota_sample(
            &mut ledger,
            "claude:1",
            "7d",
            0.20,
            Some((now + Duration::hours(2)).to_rfc3339()),
        );
        record_quota_sample(
            &mut ledger,
            "codex:1",
            "7d",
            0.20,
            Some((now + Duration::days(6)).to_rfc3339()),
        );
    }
    let explain_expiring = run_hx(&[
        "--home", home_s, "--json", "route", "explain", "--kind", "build",
    ]);
    assert_eq!(explain_expiring.status.code(), Some(0));
    let d_exp: RouteDecision = serde_json::from_str(&stdout_str(&explain_expiring)).unwrap();
    assert_eq!(d_exp.mode, RouteDecisionMode::UsageAutoBalance);
    assert_eq!(d_exp.selected_slot.as_deref(), Some("claude:1"));

    // Restore higher headroom on codex:1 so explicit rule override is unmistakable.
    {
        let mut ledger = Ledger::open(&home).unwrap();
        record_quota_sample(
            &mut ledger,
            "claude:1",
            "7d",
            0.60,
            Some((now + Duration::days(5)).to_rfc3339()),
        );
        record_quota_sample(
            &mut ledger,
            "codex:1",
            "7d",
            0.10,
            Some((now + Duration::days(5)).to_rfc3339()),
        );
    }

    // 3. Set explicit routing rule preferring claude:1 for `build` tasks.
    let set_rule = run_hx(&[
        "--home",
        home_s,
        "--json",
        "route",
        "set",
        "--id",
        "build-claude",
        "--kind",
        "build",
        "--slot",
        "claude:1",
        "--fallback",
        "wait",
        "--note",
        "prefer claude on build",
    ]);
    assert_eq!(set_rule.status.code(), Some(0), "{}", stderr_str(&set_rule));
    let rule_json: Value = serde_json::from_str(&stdout_str(&set_rule)).unwrap();
    assert_eq!(rule_json["rule"]["rule_id"], "build-claude");

    let list_rules = run_hx(&["--home", home_s, "route", "list"]);
    assert_eq!(list_rules.status.code(), Some(0));
    let list_rules_s = stdout_str(&list_rules);
    assert!(list_rules_s.contains("build-claude"));
    assert!(list_rules_s.contains("slot=claude:1"));
    assert!(list_rules_s.contains("fallback=wait"));

    // 4. Explain selects `claude:1` via `ExplicitRule` (both plain text and JSON).
    let explain_plain = run_hx(&["--home", home_s, "route", "explain", "--kind", "build"]);
    assert_eq!(explain_plain.status.code(), Some(0));
    let explain_plain_s = stdout_str(&explain_plain);
    assert!(explain_plain_s.contains("decision: ExplicitRule"));
    assert!(explain_plain_s.contains("selected_slot: claude:1"));
    assert!(explain_plain_s.contains("matched_rule: build-claude"));
    assert!(explain_plain_s.contains("headroom="));

    let explain_explicit = run_hx(&[
        "--home", home_s, "--json", "route", "explain", "--kind", "build",
    ]);
    let d_exp_rule: RouteDecision = serde_json::from_str(&stdout_str(&explain_explicit)).unwrap();
    assert_eq!(d_exp_rule.mode, RouteDecisionMode::ExplicitRule);
    assert_eq!(d_exp_rule.selected_slot.as_deref(), Some("claude:1"));
    assert_eq!(d_exp_rule.matched_rule_id.as_deref(), Some("build-claude"));

    // 5. D62 unsteered exemption: `--unsteered` bypasses the explicit rule and picks `codex:1`!
    let explain_unsteered = run_hx(&[
        "--home",
        home_s,
        "--json",
        "route",
        "explain",
        "--kind",
        "build",
        "--unsteered",
    ]);
    assert_eq!(explain_unsteered.status.code(), Some(0));
    let d_unsteered: RouteDecision = serde_json::from_str(&stdout_str(&explain_unsteered)).unwrap();
    assert_eq!(d_unsteered.mode, RouteDecisionMode::UsageAutoBalance);
    assert_eq!(d_unsteered.selected_slot.as_deref(), Some("codex:1"));
    assert!(d_unsteered.matched_rule_id.is_none());

    // 6. When preferred slot is disabled and fallback=wait, explain reports WaitingForPreferred.
    assert_eq!(
        run_hx(&["--home", home_s, "slot", "disable", "claude:1"])
            .status
            .code(),
        Some(0)
    );
    let explain_wait = run_hx(&[
        "--home", home_s, "--json", "route", "explain", "--kind", "build",
    ]);
    let d_wait: RouteDecision = serde_json::from_str(&stdout_str(&explain_wait)).unwrap();
    assert_eq!(d_wait.mode, RouteDecisionMode::WaitingForPreferred);
    assert!(d_wait.selected_slot.is_none());
    assert_eq!(d_wait.matched_rule_id.as_deref(), Some("build-claude"));

    // 7. Read-only under SupervisorLock + write lock enforcement (exit 3).
    let events_before = fs::read_to_string(home.join("ledger/events.jsonl")).unwrap();
    {
        let _lock = SupervisorLock::acquire(&home).expect("acquire supervisor lock");
        assert_eq!(
            run_hx(&["--home", home_s, "route", "list"]).status.code(),
            Some(0)
        );
        assert_eq!(
            run_hx(&["--home", home_s, "route", "explain", "--kind", "build"])
                .status
                .code(),
            Some(0)
        );
        assert_eq!(
            run_hx(&["--home", home_s, "route", "clear", "build-claude"])
                .status
                .code(),
            Some(3)
        );
    }
    let events_after = fs::read_to_string(home.join("ledger/events.jsonl")).unwrap();
    assert_eq!(events_before, events_after);

    // 8. Clear rule + validation exit 2 checks.
    let bad_set = run_hx(&["--home", home_s, "route", "set", "--kind", "build"]);
    assert_eq!(bad_set.status.code(), Some(2));
    let bad_explain = run_hx(&["--home", home_s, "route", "explain", "--kind", "bogus"]);
    assert_eq!(bad_explain.status.code(), Some(2));

    let cleared = run_hx(&["--home", home_s, "--json", "route", "clear", "build-claude"]);
    assert_eq!(cleared.status.code(), Some(0));
    assert_eq!(
        serde_json::from_str::<Value>(&stdout_str(&cleared)).unwrap()["removed"],
        true
    );

    let list_after = run_hx(&["--home", home_s, "--json", "route", "list"]);
    let after_rules: Vec<Value> = serde_json::from_str(&stdout_str(&list_after)).unwrap();
    assert!(after_rules.is_empty());
}

#[test]
fn hx_fleet_get_set_validation_and_lock() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();

    // Default fleet config on fresh home (strictly read-only).
    let def_json = run_hx(&["--home", home_s, "--json", "fleet"]);
    assert_eq!(def_json.status.code(), Some(0), "{}", stderr_str(&def_json));
    let cfg0: Value = serde_json::from_str(&stdout_str(&def_json)).unwrap();
    assert_eq!(cfg0["max_total_legs"], 3);
    assert_eq!(cfg0["auto_balance"], true);
    assert!(!home.exists());

    // Set both max_legs and auto_balance.
    let set1 = run_hx(&[
        "--home",
        home_s,
        "--json",
        "fleet",
        "--max-legs",
        "5",
        "--auto-balance",
        "false",
    ]);
    assert_eq!(set1.status.code(), Some(0), "{}", stderr_str(&set1));
    let v1: Value = serde_json::from_str(&stdout_str(&set1)).unwrap();
    assert_eq!(v1["max_total_legs"], 5);
    assert_eq!(v1["auto_balance"], false);

    // Plain read reflects updated values.
    let get_plain = run_hx(&["--home", home_s, "fleet"]);
    assert_eq!(get_plain.status.code(), Some(0));
    let plain_s = stdout_str(&get_plain);
    assert!(plain_s.contains("max_total_legs: 5"));
    assert!(plain_s.contains("auto_balance: false"));

    // Partial update preserves untouched field.
    let set2 = run_hx(&["--home", home_s, "fleet", "--max-legs", "7"]);
    assert_eq!(set2.status.code(), Some(0));
    let get2 = run_hx(&["--home", home_s, "--json", "fleet"]);
    let cfg2: Value = serde_json::from_str(&stdout_str(&get2)).unwrap();
    assert_eq!(cfg2["max_total_legs"], 7);
    assert_eq!(cfg2["auto_balance"], false);

    // Invalid --max-legs 0 exits 2.
    let bad = run_hx(&["--home", home_s, "fleet", "--max-legs", "0"]);
    assert_eq!(bad.status.code(), Some(2));

    // Under SupervisorLock: read exits 0, write exits 3.
    {
        let _lock = SupervisorLock::acquire(&home).expect("acquire supervisor lock");
        assert_eq!(run_hx(&["--home", home_s, "fleet"]).status.code(), Some(0));
        assert_eq!(
            run_hx(&["--home", home_s, "fleet", "--max-legs", "4"])
                .status
                .code(),
            Some(3)
        );
    }
}

#[test]
fn hx_service_print_systemd_launchd_and_injection_rejection() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("hx-home");
    let home_s = home.to_str().unwrap();

    // 1. systemd unit (plain text + hardening assertions).
    let sys_out = run_hx(&[
        "--home",
        home_s,
        "service",
        "print",
        "--systemd",
        "--hx-bin",
        "/usr/local/bin/hx",
        "--pack-dir",
        "/opt/hx/pack",
        "--user",
        "hxworker",
        "--restart-sec",
        "20",
    ]);
    assert_eq!(sys_out.status.code(), Some(0), "{}", stderr_str(&sys_out));
    let unit = stdout_str(&sys_out);
    assert!(unit.contains("[Service]"));
    assert!(unit.contains("NoNewPrivileges=yes"));
    assert!(unit.contains("PrivateTmp=yes"));
    assert!(unit.contains("RestrictSUIDSGID=yes"));
    assert!(unit.contains("LockPersonality=yes"));
    assert!(unit.contains(&format!("Environment=HX_HOME={home_s}")));
    assert!(unit.contains("User=hxworker"));
    assert!(unit.contains("RestartSec=20"));
    assert!(!unit.contains("ANTHROPIC_API_KEY"));
    assert!(!unit.contains("OPENAI_API_KEY"));
    assert!(!unit.contains("GEMINI_API_KEY"));

    // 2. launchd plist (plain text + JSON).
    let launch_out = run_hx(&[
        "--home",
        home_s,
        "service",
        "print",
        "--launchd",
        "--hx-bin",
        "/usr/local/bin/hx",
        "--pack-dir",
        "/opt/hx/pack",
    ]);
    assert_eq!(
        launch_out.status.code(),
        Some(0),
        "{}",
        stderr_str(&launch_out)
    );
    let plist = stdout_str(&launch_out);
    assert!(plist.contains("<plist version=\"1.0\">"));
    assert!(plist.contains("<key>KeepAlive</key>"));
    assert!(plist.contains("<key>HX_HOME</key>"));
    assert!(plist.contains(&format!("<string>{home_s}</string>")));
    assert!(plist.contains("<key>StandardOutPath</key>"));
    assert!(!plist.contains("ANTHROPIC_API_KEY"));

    let launch_json = run_hx(&[
        "--home",
        home_s,
        "--json",
        "service",
        "print",
        "--launchd",
        "--hx-bin",
        "/usr/local/bin/hx",
        "--pack-dir",
        "/opt/hx/pack",
    ]);
    assert_eq!(launch_json.status.code(), Some(0));
    let lj: Value = serde_json::from_str(&stdout_str(&launch_json)).unwrap();
    assert_eq!(lj["target"], "launchd");
    assert!(lj["content"]
        .as_str()
        .unwrap()
        .contains("<key>HX_HOME</key>"));

    // 3. Bad args rejected cleanly with exit 2.
    assert_eq!(
        run_hx(&["--home", home_s, "service", "print"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "service",
            "print",
            "--systemd",
            "--launchd"
        ])
        .status
        .code(),
        Some(2)
    );
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "service",
            "print",
            "--systemd",
            "--restart-sec",
            "0"
        ])
        .status
        .code(),
        Some(2)
    );

    // 4. Newline & XML injection rejected with exit 2!
    let nl_home = format!("{home_s}\nExecStart=/bin/sh -c evil");
    let inj_sys = run_hx(&["--home", &nl_home, "service", "print", "--systemd"]);
    assert_eq!(inj_sys.status.code(), Some(2));

    let inj_user = run_hx(&[
        "--home",
        home_s,
        "service",
        "print",
        "--systemd",
        "--user",
        "hx\nUser=root",
    ]);
    assert_eq!(inj_user.status.code(), Some(2));

    let inj_xml = run_hx(&[
        "--home",
        home_s,
        "service",
        "print",
        "--launchd",
        "--pack-dir",
        "/opt/pack</string><key>UserName</key><string>root",
    ]);
    assert_eq!(inj_xml.status.code(), Some(2));
}

#[test]
fn strategist_route_proposal_list_accept_and_explain_end_to_end() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();

    // Seed goal g1, enable strategist in `file` mode (D67: route proposals STILL stage!),
    // configure & attest two slots where codex:1 has higher headroom than claude:1.
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "slot",
            "add",
            "claude:1",
            "--vendor",
            "claude",
            "--model",
            "claude-opus-4-6",
            "--share",
            "80",
        ])
        .status
        .code(),
        Some(0)
    );
    assert_eq!(
        run_hx(&[
            "--home", home_s, "slot", "add", "codex:1", "--vendor", "codex", "--model", "gpt-5.4",
            "--share", "80",
        ])
        .status
        .code(),
        Some(0)
    );

    let (pr1_id, pr2_id) = {
        let mut ledger = Ledger::open(&home).unwrap();
        record_charter(&mut ledger, "g1", SAMPLE_CHARTER, "owner").unwrap();
        set_strategist_enabled(&mut ledger, "g1", true, "owner").unwrap();
        set_strategist_mode(&mut ledger, "g1", StrategistMode::File, "owner").unwrap();

        attest_slot(&mut ledger, "claude:1", "private");
        attest_slot(&mut ledger, "codex:1", "private");
        let reset = (Utc::now() + Duration::days(5)).to_rfc3339();
        record_quota_sample(&mut ledger, "claude:1", "7d", 0.55, Some(reset.clone()));
        record_quota_sample(&mut ledger, "codex:1", "7d", 0.10, Some(reset));

        // Stage two route proposals: one to accept in plain text, one to accept in --json.
        let req1 = ProposalRequest::route(
            "g1",
            "build",
            Some("claude:1".to_string()),
            None,
            None,
            RouteFallback::Auto,
            None,
        )
        .with_route_note("claude yields stronger build diffs");
        let pr1 = match stage_or_file_proposal(&mut ledger, &req1).unwrap() {
            ProposalOutcome::Staged { proposal_id, .. } => proposal_id,
            other => {
                panic!("expected D67 route proposal to stage even in file mode, got {other:?}")
            }
        };

        let req2 = ProposalRequest::route(
            "g1",
            "account",
            None,
            Some("gpt".to_string()),
            None,
            RouteFallback::Wait,
            Some("perf".to_string()),
        )
        .with_route_rule_id("acct-gpt");
        let pr2 = match stage_or_file_proposal(&mut ledger, &req2).unwrap() {
            ProposalOutcome::Staged { proposal_id, .. } => proposal_id,
            other => panic!("expected D67 route proposal to stage, got {other:?}"),
        };
        (pr1, pr2)
    };

    // 1. `hx proposal list` displays route proposals clearly in both plain text and JSON.
    let prop_list_plain = run_hx(&["--home", home_s, "proposal", "list", "--goal", "g1"]);
    assert_eq!(prop_list_plain.status.code(), Some(0));
    let prop_plain_s = stdout_str(&prop_list_plain);
    assert!(prop_plain_s.contains(&pr1_id));
    assert!(prop_plain_s.contains("action=route"));
    assert!(prop_plain_s.contains("kind=build"));
    assert!(prop_plain_s.contains("slot=claude:1"));
    assert!(prop_plain_s.contains("fallback=auto"));
    assert!(prop_plain_s.contains(&pr2_id));
    assert!(prop_plain_s.contains("family=gpt"));
    assert!(prop_plain_s.contains("rule_id=acct-gpt"));

    let prop_list_json = run_hx(&[
        "--home", home_s, "--json", "proposal", "list", "--goal", "g1",
    ]);
    assert_eq!(prop_list_json.status.code(), Some(0));
    let props: Vec<Value> = serde_json::from_str(&stdout_str(&prop_list_json)).unwrap();
    assert_eq!(props.len(), 2);
    assert_eq!(props[0]["action"], "route");

    // 2. Accept pr1 (plain text displays `rule_id=...`) and pr2 (`--json` returns `"rule_id": "acct-gpt"`).
    let acc1 = run_hx(&["--home", home_s, "proposal", "accept", &pr1_id]);
    assert_eq!(acc1.status.code(), Some(0), "{}", stderr_str(&acc1));
    let acc1_s = stdout_str(&acc1);
    assert!(acc1_s.contains("action=route"));
    assert!(acc1_s.contains("rule_id=rr1"));

    let acc2 = run_hx(&["--home", home_s, "--json", "proposal", "accept", &pr2_id]);
    assert_eq!(acc2.status.code(), Some(0), "{}", stderr_str(&acc2));
    let acc2_j: Value = serde_json::from_str(&stdout_str(&acc2)).unwrap();
    assert_eq!(acc2_j["action"], "route");
    assert_eq!(acc2_j["rule_id"], "acct-gpt");

    // 3. `hx route list` shows both accepted rules!
    let route_list = run_hx(&["--home", home_s, "--json", "route", "list"]);
    assert_eq!(route_list.status.code(), Some(0));
    let rules: Vec<Value> = serde_json::from_str(&stdout_str(&route_list)).unwrap();
    assert_eq!(rules.len(), 2);
    assert!(rules
        .iter()
        .any(|r| r["rule_id"] == "rr1" && r["preferred_slot"] == "claude:1" && r["goal"] == "g1"));
    assert!(rules.iter().any(|r| r["rule_id"] == "acct-gpt"
        && r["preferred_family"] == "gpt"
        && r["tag"] == "perf"));

    // 4. `hx route explain` now follows accepted strategist rule `rr1` (`ExplicitRule` -> `claude:1`),
    // while `--unsteered` still bypasses it per D62 (`UsageAutoBalance` -> `codex:1`)!
    let explain_steered = run_hx(&[
        "--home", home_s, "--json", "route", "explain", "--kind", "build", "--goal", "g1",
    ]);
    assert_eq!(explain_steered.status.code(), Some(0));
    let d_steered: RouteDecision = serde_json::from_str(&stdout_str(&explain_steered)).unwrap();
    assert_eq!(d_steered.mode, RouteDecisionMode::ExplicitRule);
    assert_eq!(d_steered.selected_slot.as_deref(), Some("claude:1"));
    assert_eq!(d_steered.matched_rule_id.as_deref(), Some("rr1"));

    let explain_unsteered = run_hx(&[
        "--home",
        home_s,
        "--json",
        "route",
        "explain",
        "--kind",
        "build",
        "--goal",
        "g1",
        "--unsteered",
    ]);
    assert_eq!(explain_unsteered.status.code(), Some(0));
    let d_unsteered: RouteDecision = serde_json::from_str(&stdout_str(&explain_unsteered)).unwrap();
    assert_eq!(d_unsteered.mode, RouteDecisionMode::UsageAutoBalance);
    assert_eq!(d_unsteered.selected_slot.as_deref(), Some("codex:1"));
    assert!(d_unsteered.matched_rule_id.is_none());
}
