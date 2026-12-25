//! End-to-end M1 acceptance tests (`hx test m1`, owner CLI commands, single-instance lock,
//! M1-T05 night verifier, and seeded multi-hour toy rehearsal with random faults).

use chrono::{DateTime, Duration, TimeZone, Utc};
use hx_adapters::clock::{Clock, TestClock};
use hx_adapters::stub::{
    build_claude_stub_adapter, scenario_m1_t01a_quota_with_reset,
    scenario_m1_t01c_throttle_with_quota_left, scenario_m1_t01d_bare_429_large_context,
    scenario_m1_t01g_always_fail, StubQuotaEntry, StubScenario, StubStep, StubWriteFile,
};
use hx_bench::alerts::MemoryAlertSink;
use hx_bench::common::BenchError;
use hx_bench::host_faults::{DiskSpaceProbe, DiskUsage, FakeNetworkProbe};
use hx_bench::morning::{build_morning_view, read_status_view, verify_night_ledger};
use hx_bench::supervisor::{
    admit_owner_question, apply_owner_command, OwnerCommand, Supervisor, SupervisorConfig,
    SupervisorLock, TestHostClockBridge,
};
use hx_bench::worker_zone::seed_bare_repo_from_tree;
use hx_core::Ledger;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use tempfile::TempDir;

fn hx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hx"))
}

fn toy_pack_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs/toy")
        .canonicalize()
        .expect("canonicalize packs/toy")
}

fn find_target_bin(name: &str) -> PathBuf {
    let hx = hx_bin();
    let dir = hx.parent().expect("hx parent");
    let direct = dir.join(name);
    if direct.is_file() {
        return direct;
    }
    let parent = dir.parent().expect("target debug dir").join(name);
    if parent.is_file() {
        return parent;
    }
    panic!("binary '{name}' not found next to {}", hx.display());
}

fn run_hx(home: &Path, args: &[&str]) -> Output {
    Command::new(hx_bin())
        .arg("--home")
        .arg(home)
        .arg("--pack")
        .arg(toy_pack_dir())
        .args(args)
        .output()
        .expect("spawn hx")
}

#[test]
fn hx_test_m1_t01_t02_t03_t04_all_pass_and_t05_is_honest_not_run() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");

    for group in ["M1-T01", "M1-T02", "M1-T03", "M1-T04"] {
        let out = run_hx(&home, &["test", "m1", group]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "hx test m1 {group} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            !stdout.contains(" fail "),
            "unexpected failure line in {group}:\n{stdout}"
        );
    }

    // M1-T05 without --night-ledger MUST honestly report `not run` with exit code 1!
    let t05 = run_hx(&home, &["test", "m1", "M1-T05"]);
    let t05_out = String::from_utf8_lossy(&t05.stdout);
    assert_eq!(
        t05.status.code(),
        Some(1),
        "M1-T05 without --night-ledger must exit 1, stdout:\n{t05_out}"
    );
    assert!(
        t05_out.contains("M1-T05") && t05_out.contains("not run"),
        "expected honest not run for M1-T05, got:\n{t05_out}"
    );
}

#[test]
fn single_instance_supervisor_lockfile_rejects_second_instance() {
    let tmp = TempDir::new().unwrap();
    let lock1 = SupervisorLock::acquire(tmp.path()).expect("first lock succeeds");
    let err = SupervisorLock::acquire(tmp.path())
        .err()
        .expect("second lock must fail");
    assert!(matches!(err, BenchError::SupervisorAlreadyRunning));
    drop(lock1);
    let _lock2 = SupervisorLock::acquire(tmp.path()).expect("lock succeeds after release");
}

#[test]
fn owner_cli_commands_status_morning_lease_pause_resume_drain_stop_ask_pin_drop_reopen_import() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");

    // Seed a base + closure claim so we can test duplicate/closure admission, status, and morning view.
    {
        let mut ledger = Ledger::open(&home).unwrap();
        let art = "a".repeat(64);
        let commit = "c".repeat(40);
        ledger
            .append(
                "artifact.built",
                "bench",
                json!({
                    "hash": art,
                    "commit": commit,
                    "use": "base",
                    "toolchain": "toy-py 1",
                    "flags": "rel",
                }),
            )
            .unwrap();
        ledger
            .append(
                "base.changed",
                "bench",
                json!({
                    "id": "b1",
                    "commit": commit,
                    "artifact": art,
                    "origin": "public",
                    "lineage": "main",
                    "class": "open",
                }),
            )
            .unwrap();
        ledger
            .append(
                "claim.added",
                "bench",
                json!({
                    "id": "c1",
                    "kind": "price",
                    "statement": "Removing alpha saves 2.0 units",
                    "origin": "measured",
                    "evidence": [],
                    "base": "b1",
                    "scope": "arm A on b1",
                    "class": "private",
                    "removed": "alpha",
                    "value": 2.0,
                    "se": 0.15,
                    "jobs": 2,
                    "pool": "alpha",
                }),
            )
            .unwrap();
        ledger
            .append(
                "claim.added",
                "owner",
                json!({
                    "id": "c2",
                    "kind": "closure",
                    "statement": "Unrolled table form failed on b1",
                    "origin": "read",
                    "evidence": [],
                    "base": "b1",
                    "scope": "unrolled table on b1",
                    "class": "private",
                    "form": "unrolled table",
                    "reason": "no gain measured",
                    "source_line": "old_notes.md:4",
                }),
            )
            .unwrap();
    }

    // 1. `hx status` works with supervisor DOWN and says so.
    let st = run_hx(&home, &["status"]);
    assert_eq!(st.status.code(), Some(0));
    let st_text = String::from_utf8_lossy(&st.stdout);
    assert!(st_text.contains("supervisor: DOWN"), "status:\n{st_text}");
    assert!(st_text.contains("Champion:"), "status:\n{st_text}");
    assert!(st_text.contains("Open pools:"), "status:\n{st_text}");
    assert!(st_text.contains("Needs a decision:"), "status:\n{st_text}");

    // 2. `hx lease 24h`, inspect `hx lease`, `hx lease off`, invalid duration -> exit 2.
    assert_eq!(run_hx(&home, &["lease", "24h"]).status.code(), Some(0));
    let lease_show = run_hx(&home, &["lease"]);
    assert_eq!(lease_show.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&lease_show.stdout).contains("lease active"));
    assert_eq!(
        run_hx(&home, &["lease", "notaduration"]).status.code(),
        Some(2)
    );
    assert_eq!(run_hx(&home, &["lease", "off"]).status.code(), Some(0));

    // 3. `hx pause`, `hx pause --provider claude`, `hx drain`, `hx stop` (writes STOP file!), `hx resume` (removes STOP file!).
    assert_eq!(run_hx(&home, &["pause"]).status.code(), Some(0));
    assert_eq!(
        run_hx(&home, &["pause", "--provider", "claude"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(run_hx(&home, &["drain"]).status.code(), Some(0));
    assert_eq!(run_hx(&home, &["stop"]).status.code(), Some(0));
    assert!(
        home.join("STOP").exists(),
        "hx stop must write STOP file even with supervisor down"
    );
    assert_eq!(run_hx(&home, &["resume"]).status.code(), Some(0));
    assert!(
        !home.join("STOP").exists(),
        "hx resume must clear STOP file"
    );

    // 4. `hx ask` admission: valid question passes; duplicate on same pool refused (exit 1); closed form refused (exit 1)!
    let ask1 = run_hx(
        &home,
        &[
            "ask",
            "--kind",
            "build",
            "--pool",
            "alpha",
            "--target",
            "2.0",
            "--class",
            "private",
            "Capture alpha pool",
        ],
    );
    assert_eq!(ask1.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&ask1.stdout).contains("q1"));

    let ask_dup = run_hx(
        &home,
        &[
            "ask",
            "--kind",
            "build",
            "--pool",
            "alpha",
            "Another alpha question",
        ],
    );
    assert_eq!(ask_dup.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&ask_dup.stdout).contains("duplicate"));

    let ask_closed = run_hx(
        &home,
        &[
            "ask",
            "--kind",
            "build",
            "--pool",
            "beta",
            "Try the unrolled table optimization",
        ],
    );
    assert_eq!(ask_closed.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&ask_closed.stdout).contains("closure"));

    // 5. `hx pin q1`, `hx pin q1 --off`, `hx drop q1 --reason ...` (NO closure claim!), `hx reopen q1`, `hx reopen c2`.
    assert_eq!(run_hx(&home, &["pin", "q1"]).status.code(), Some(0));
    assert_eq!(
        run_hx(&home, &["pin", "q1", "--off"]).status.code(),
        Some(0)
    );
    assert_eq!(
        run_hx(&home, &["drop", "q1", "--reason", "deprioritized"])
            .status
            .code(),
        Some(0)
    );
    // Verify `hx drop` wrote ZERO new closure claims (only c2 exists)!
    {
        let ledger = Ledger::open(&home).unwrap();
        let closures: i64 = ledger
            .connection()
            .query_row(
                "SELECT COUNT(1) FROM claim WHERE kind = 'closure'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(closures, 1, "hx drop must NEVER create a closure claim");
    }
    assert_eq!(
        run_hx(&home, &["reopen", "q1", "--reason", "revisit"])
            .status
            .code(),
        Some(0)
    );
    let reopen_cl = run_hx(&home, &["reopen", "c2", "--reason", "new counter evidence"]);
    assert_eq!(reopen_cl.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&reopen_cl.stdout).contains("q2"));

    // 6. `hx import` with --dry-run and live import.
    let notes_path = tmp.path().join("notes.jsonl");
    fs::write(
        &notes_path,
        concat!(
            r#"{"kind":"price","statement":"Gamma overhead 1.8","removed":"gamma","value":1.8,"pool":"gamma","base":"b0","scope":"arm G","origin":"measured","source_line":"legacy.md:9"}"#,
            "\n",
            r#"{"kind":"fact","statement":"No source line here"}"#,
            "\n"
        ),
    )
    .unwrap();
    let dry = run_hx(
        &home,
        &["import", notes_path.to_str().unwrap(), "--dry-run"],
    );
    assert_eq!(dry.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&dry.stdout).contains("kept=1 downgraded=0 dropped=1"));

    let imp = run_hx(&home, &["import", notes_path.to_str().unwrap()]);
    assert_eq!(imp.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&imp.stdout).contains("kept=1 downgraded=0 dropped=1"));

    // 7. `hx status --morning` generates Markdown morning view with record IDs and writes file!
    let morn = run_hx(&home, &["status", "--morning"]);
    assert_eq!(morn.status.code(), Some(0));
    let md = String::from_utf8_lossy(&morn.stdout);
    assert!(md.contains("# Morning View"), "morning:\n{md}");
    assert!(md.contains("## 1. Verdicts"), "morning:\n{md}");
    assert!(md.contains("## 2. Closures"), "morning:\n{md}");
    assert!(
        md.contains("[c1]"),
        "morning should cite price claim id [c1]:\n{md}"
    );
    assert!(
        md.contains("[c2]"),
        "morning should cite closure claim id [c2]:\n{md}"
    );

    let status_json = run_hx(&home, &["status", "--json"]);
    assert_eq!(status_json.status.code(), Some(0));
    let parsed: Value = serde_json::from_slice(&status_json.stdout).unwrap();
    assert_eq!(parsed["controls"]["supervisor_running"], json!(false));
}

#[test]
fn m1_t05_night_verifier_passes_valid_12h_recorded_ledger() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("night_home");
    let mut ledger = Ledger::open(&home).unwrap();

    let art = "a".repeat(64);
    let commit = "b".repeat(40);
    let brief_h = ledger.store_blob(b"brief").unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": art, "commit": commit, "use": "base", "toolchain": "t", "flags": "f"}),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": "b1", "commit": commit, "artifact": art, "origin": "public", "lineage": "main", "class": "open"}),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "owner",
            json!({"id": "q1", "kind": "account", "statement": "Account alpha", "class": "private", "origin": "owner", "card_allowance": 3, "base": "b1"}),
        )
        .unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l1", "question": "q1", "family": "claude", "provider": "claude",
                "model": "claude-sonnet", "tool_version": "2.1.358", "base": "b1", "commit": commit,
                "brief": brief_h, "quota_before": [{"window": "week", "used": 0.10}]
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l1", "state": "closed", "end_class": "OK",
                "quota_after": [{"window": "week", "used": 0.11}]
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.changed",
            "runner",
            json!({"id": "q1", "state": "closed", "answer": "decisive", "reason": "l1"}),
        )
        .unwrap();
    drop(ledger);

    // Rewrite timestamps in events.jsonl to simulate a 12.5-hour unattended night, then rebuild view!
    let events_path = home.join("ledger/events.jsonl");
    let raw = fs::read_to_string(&events_path).unwrap();
    let t0 = Utc.with_ymd_and_hms(2027, 3, 1, 20, 0, 0).unwrap();
    let mut new_lines = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let mut ev: Value = serde_json::from_str(line).unwrap();
        let ts = match idx {
            0..=2 => t0 - Duration::minutes(10),
            3 => t0, // leg.started
            4 => t0 + Duration::hours(12),
            _ => t0 + Duration::hours(12) + Duration::minutes(30),
        };
        ev["ts"] = json!(ts.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
        new_lines.push(serde_json::to_string(&ev).unwrap());
    }
    fs::write(&events_path, new_lines.join("\n") + "\n").unwrap();
    let mut rebuilt = Ledger::open(&home).unwrap();
    rebuilt.rebuild().unwrap();
    drop(rebuilt);

    let rep = verify_night_ledger(&home).unwrap();
    assert!(
        rep.passed,
        "expected night verifier pass, failures={:?}",
        rep.failures
    );

    // Also test through `hx test m1 M1-T05 --night-ledger <home>`!
    let out = run_hx(
        &tmp.path().join("cli_home"),
        &[
            "test",
            "m1",
            "M1-T05",
            "--night-ledger",
            home.to_str().unwrap(),
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stdout:\n{stdout}");
    assert!(stdout.contains("M1-T05 pass"), "stdout:\n{stdout}");
}

struct PlentyDisk;
impl DiskSpaceProbe for PlentyDisk {
    fn usage(&self, _path: &Path) -> hx_bench::common::Result<DiskUsage> {
        Ok(DiskUsage {
            total_bytes: 100 * 1024 * 1024 * 1024,
            available_bytes: 80 * 1024 * 1024 * 1024,
        })
    }
}

/// M1-14 toy rehearsal: simulated multi-hour toy night with deterministic seeded random faults
/// (`QUOTA`, `THROTTLE`, `CONTEXT`, `ERROR`, and clean completions), verifying question closure,
/// zero lost questions, zero running legs, consistent rebuild, and morning view generation!
#[test]
fn m1_14_simulated_multi_hour_toy_rehearsal_with_random_faults() {
    let seed: u64 = 0x5EED_1427_u64.wrapping_add(1337); // fixed deterministic seed
    println!("m1_14_toy_rehearsal seed={seed}");

    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    let work = root.join("work");
    let repo = root.join("source.git");
    let eval = root.join("eval");
    let scenarios = root.join("scenarios");
    fs::create_dir_all(&scenarios).unwrap();

    let seed_tree = root.join("seed_tree");
    fs::create_dir_all(seed_tree.join("solver")).unwrap();
    fs::write(
        seed_tree.join("solver/toy.toml"),
        "lineage = \"main\"\nbase_gain = 0.0\nsetup_s = 1.0\nwrong_output = -1\nwrong_all = false\nfail_build = false\nbuild_seconds = 0.0\nrun_seconds = 0.0\ncrash_at_trial = -1\n",
    )
    .unwrap();
    let base_commit = seed_bare_repo_from_tree(&repo, &seed_tree, "rehearsal base").unwrap();

    let start_ts: DateTime<Utc> = Utc.with_ymd_and_hms(2027, 2, 15, 20, 0, 0).unwrap();
    let clock = Arc::new(TestClock::new(start_ts));
    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let stub_bin = find_target_bin("hx-stub");

    let make_clean = |qid: &str, used: f64, now: DateTime<Utc>| StubScenario {
        v: 1,
        imitates: "claude".to_string(),
        tool_version: "2.1.358".to_string(),
        origin: "documented".to_string(),
        origin_note: Some("rehearsal clean account".to_string()),
        quota: vec![StubQuotaEntry {
            window: "week".to_string(),
            used_fraction: Some(used),
            resets_at: Some(json!((now + Duration::days(5)).to_rfc3339())),
            window_duration_secs: None,
            source: Some("status line".to_string()),
        }],
        steps: vec![StubStep {
            write: Some(StubWriteFile {
                path: "result.json".to_string(),
                content: Some(
                    json!({
                        "v": 1,
                        "question": qid,
                        "answer": "decisive",
                        "summary": "Rehearsal account table completed.",
                        "commit": "last",
                        "evidence": ["c1"],
                        "account": [
                            {
                                "what": "loop overhead",
                                "must": 1.0,
                                "does": 3.0,
                                "excess": 2.0,
                                "unit": "unit",
                                "owner": "solver/toy.toml",
                                "evidence": ["c1"]
                            }
                        ],
                        "cards": [],
                        "surprises": [],
                        "unfinished": ""
                    })
                    .to_string(),
                ),
                from: None,
            }),
            stdout: Some(
                json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": false,
                    "result": "Done",
                    "usage": {"input_tokens": 1800, "output_tokens": 250}
                })
                .to_string(),
            ),
            ..Default::default()
        }],
        exit_code: Some(0),
        ignore_sigterm: false,
        hang_forever: false,
        expect: None,
    };

    let init_path = scenarios.join("init.json");
    make_clean("q1", 0.10, start_ts)
        .write_to_path(&init_path)
        .unwrap();
    let adapter =
        build_claude_stub_adapter(stub_bin.clone(), &init_path, None, "2.1.358", clock.clone());

    let mut cfg = SupervisorConfig::new(&home, &work, toy_pack_dir(), &repo, &eval);
    cfg.eval_binary = Some(find_target_bin("hx-eval"));
    cfg.ask_binary = Some(find_target_bin("hx-ask"));
    cfg.stop_sigterm_grace_ms = 200;

    let mut sup = Supervisor::start(
        cfg,
        Box::new(adapter),
        clock.clone(),
        host_clock,
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDisk),
        MemoryAlertSink::new(),
    )
    .unwrap();

    let eval_agent = sup.eval_agent().clone();
    sup.bench_mut()
        .prepare_base(&base_commit, &eval_agent)
        .unwrap();
    let base_id = sup.ledger().latest_base().unwrap().unwrap().0;
    sup.ledger_mut()
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "fact",
                "statement": "Baseline standing counter shows 3.0 units spent in loop overhead",
                "origin": "measured",
                "evidence": [],
                "base": base_id,
                "class": "private",
            }),
        )
        .unwrap();
    apply_owner_command(
        &home,
        sup.ledger_mut(),
        "lease_night",
        &OwnerCommand::Lease {
            duration_secs: Some(16 * 3600),
            off: false,
        },
        start_ts,
    )
    .unwrap();

    // Seed 3 account questions across toy subsystems.
    let q1 = admit_owner_question(
        sup.ledger_mut(),
        "account",
        "Account alpha subsystem",
        Some("alpha"),
        None,
        "private",
        None,
    )
    .unwrap()
    .unwrap();
    let q2 = admit_owner_question(
        sup.ledger_mut(),
        "account",
        "Account beta subsystem",
        Some("beta"),
        None,
        "private",
        None,
    )
    .unwrap()
    .unwrap();
    let q3 = admit_owner_question(
        sup.ledger_mut(),
        "account",
        "Account gamma subsystem",
        Some("gamma"),
        None,
        "private",
        None,
    )
    .unwrap()
    .unwrap();

    // Deterministic seeded fault sequence across ~13 simulated hours:
    // Step 0: THROTTLE -> backoff -> wake
    // Step 1: CONTEXT -> compact brief successor
    // Step 2: clean close q1
    // Step 3: QUOTA(resets_at = +2h) -> sleep past reset+jitter -> wake
    // Step 4: ERROR (failure 1 on q2) -> requeue
    // Step 5: clean close q2
    // Step 6: clean close q3
    let mut rng = seed;
    let mut next_rand = || -> u64 {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        rng >> 33
    };

    let fault_plan = [
        ("throttle", q1.as_str()),
        ("context", q1.as_str()),
        ("ok", q1.as_str()),
        ("quota", q2.as_str()),
        ("error", q2.as_str()),
        ("ok", q2.as_str()),
        ("ok", q3.as_str()),
    ];

    let build_step_adapter = |idx: usize, kind: &str, target_q: &str, now: DateTime<Utc>| {
        let sc_path = scenarios.join(format!("step_{idx}_{kind}.json"));
        let used = 0.10 + (idx as f64) * 0.004; // 0.4 quota points/leg (within D32 2.0pt early-leg cap)
        let sc = match kind {
            "throttle" => {
                let mut s = scenario_m1_t01c_throttle_with_quota_left();
                s.quota[0].used_fraction = Some(used);
                s
            }
            "context" => {
                let mut s = scenario_m1_t01d_bare_429_large_context();
                s.quota[0].used_fraction = Some(used);
                s
            }
            "quota" => {
                let resets = now + Duration::hours(2);
                let mut s = scenario_m1_t01a_quota_with_reset(resets.timestamp());
                s.quota[0].used_fraction = Some(used);
                s.quota[0].resets_at = Some(json!((now + Duration::days(5)).to_rfc3339()));
                s
            }
            "error" => {
                let mut s = scenario_m1_t01g_always_fail();
                s.quota[0].used_fraction = Some(used);
                s
            }
            _ => make_clean(target_q, used, now),
        };
        sc.write_to_path(&sc_path).unwrap();
        build_claude_stub_adapter(stub_bin.clone(), &sc_path, None, "2.1.358", clock.clone())
    };

    // Install step 0 adapter and start step 0 leg.
    sup.replace_adapter(Box::new(build_step_adapter(
        0,
        fault_plan[0].0,
        fault_plan[0].1,
        clock.now(),
    )));
    let _r0 = sup.tick().unwrap();

    for idx in 0..fault_plan.len() {
        let (kind, _) = fault_plan[idx];
        assert!(
            sup.wait_for_active_legs_exit(5000).unwrap(),
            "step {idx} ({kind}) child did not exit"
        );
        clock.advance_mins(30 + (next_rand() % 30) as i64);

        // Pre-install next step's adapter BEFORE finalizing tick so Phase 9 dispatches the next step's scenario!
        if idx + 1 < fault_plan.len() {
            let (next_kind, next_q) = fault_plan[idx + 1];
            sup.replace_adapter(Box::new(build_step_adapter(
                idx + 1,
                next_kind,
                next_q,
                clock.now(),
            )));
        }

        let _r = sup.tick().unwrap();

        // If step `idx` closed the provider (throttle/quota), advance virtual clock past wake-up and dispatch next step!
        if idx + 1 < fault_plan.len() && sup.active_legs().is_empty() {
            if let Some(until) = sup.pacer().provider("claude").unwrap().state.until() {
                let extra = Duration::minutes(1 + (next_rand() % 5) as i64);
                clock.set(until + extra);
                // Re-write next adapter with fresh resets_at relative to new clock time.
                let (next_kind, next_q) = fault_plan[idx + 1];
                sup.replace_adapter(Box::new(build_step_adapter(
                    idx + 1,
                    next_kind,
                    next_q,
                    clock.now(),
                )));
                let _rw = sup.tick().unwrap();
            }
        }
    }

    let _ = sup.execute_stop().unwrap();

    // Verify all 3 questions closed cleanly, 0 legs running, and rebuild matches live view!
    let closed_count: i64 = sup
        .ledger()
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM question WHERE state = 'closed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        closed_count, 3,
        "expected all 3 toy rehearsal questions closed"
    );
    let running_legs: i64 = sup
        .ledger()
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM leg WHERE state IN ('starting', 'running')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(running_legs, 0);

    let live = sup.ledger().export_all_tables_canonical().unwrap();
    sup.ledger_mut().rebuild().unwrap();
    let rebuilt = sup.ledger().export_all_tables_canonical().unwrap();
    assert_eq!(live, rebuilt, "rehearsal ledger rebuild mismatch");

    // Verify read-only status and morning view build cleanly from the rehearsal ledger!
    let status = read_status_view(&home, clock.now()).unwrap();
    assert_eq!(status.open_questions, 0);
    let morning = build_morning_view(&home, clock.now()).unwrap();
    assert!(morning.markdown.contains("# Morning View"));
    assert!(morning.limits_and_throttles >= 2);
}
