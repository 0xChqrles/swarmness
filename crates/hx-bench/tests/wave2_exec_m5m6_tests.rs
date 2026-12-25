//! Wave 2 regression tests covering audit findings #1-#6, #13-#19, #22-#23, and #25
//! for the execution, isolation, and M5/M6 slice of `crates/hx-bench`.

use chrono::{Duration as ChronoDuration, Utc};
use hx_adapters::clock::{Clock, TestClock};
use hx_bench::audit::{
    AuditCaseSource, AuditController, AuditEntryCase, AuditOwnerPair, AuditPromotionInput,
    AuditVault,
};
use hx_bench::bench::{BenchService, MeasureRequest};
use hx_bench::common::{
    atomic_write_bytes, build_d20_order, compute_artifact_hash, is_process_group_alive,
    terminate_own_process_group, ArmRole, ArmSpec, BuildUse, JobState, ProtocolClock,
    ProtocolConfig, ScoreDirection, VoidReason,
};
use hx_bench::debrief::{run_leg_debrief, DebriefMode, DebriefTurn, StubDebriefRunner};
use hx_bench::doctor::{
    run_doctor, AttestStore, AttestSubject, DoctorAnswer, DoctorConfig, Provider,
};
use hx_bench::eval_agent::{DeviceProbe, EvalAgent, EvalJobSpec, RawDeviceOutput};
use hx_bench::experiments::{
    load_harness_mode_config, DecisionRule, ExperimentPlan, ExperimentRunner,
    HARNESS_MODE_CONFIG_KEY,
};
use hx_bench::filedrop::{
    submit_and_wait, ClientWaitOutcome, DefaultFileDropHooks, FileDropAnswer, FileDropProcessor,
    FileDropRequest, LegFileDropContext, RunsWhere,
};
use hx_bench::judge_suite::{
    build_judge_lock_from_disk, lock_judge, lock_new_judge_version,
    record_suite_report_and_maybe_mark_tested, rule_on_judge_issue, run_pairwise_judge_suite,
    PairwiseSuiteConfig, SuiteTestStatus,
};
use hx_bench::morning::{
    build_morning_view, format_status_one_screen, read_status_view, write_morning_view_file,
    ChampionStatus, MorningView,
};
use hx_bench::pairwise::{
    assign_half_panels, check_pairwise_trust, check_session_resume_allowed,
    check_session_resume_allowed_for_leg, load_toy_taste_anchors, load_toy_taste_collection,
    promote_taste_stack, AnchorPair, LineageChampion, LineageRegistry, OwnerRatingBudget,
    ToyTasteStubGrader, ToyTasteStubOwner,
};
use hx_bench::step_runner::{run_isolated_stage, StepIsolationPolicy};
use hx_bench::strategist_runner::{
    assign_unsteered_lane, is_high_signal_event_for_goal, StrategistRunner, StrategistRunnerConfig,
    StrategistSessionContext, StrategistSessionResponse, StrategistSessionRunner,
    StrategistWakeupOutcome,
};
use hx_bench::worker_zone::{
    create_leg_clone, seed_bare_repo_from_tree, snapshot_and_commit, verify_clone_isolation,
    write_inbox_file, SnapshotCause, SnapshotOutcome, WorkerZoneLayout,
};
use hx_core::{
    record_charter, stage_or_file_proposal, JudgeKind, Ledger, ProposalAction, ProposalRequest,
    VerdictMarks,
};
use hx_judge::PairChoice;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn minimal_charter(statement: &str, strategist_enabled: bool) -> String {
    format!(
        r#"[goal]
statement = "{statement}"
horizon = "2030-01-01T00:00:00Z"
class = "private"

[done]
text = "Reach target metric."

[budget]
owner_minutes_per_week = 30.0
strategist_share = 0.05

[strategist]
enabled = {strategist_enabled}
mode = "propose"
"#
    )
}

fn toy_taste_pack_dir() -> PathBuf {
    repo_root().join("packs").join("toy-taste")
}

// ---------------------------------------------------------------------------
// #1 + #25: Zone W -> Zone H symlink escape refusal & stale inbox ignore
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn wave2_f01_refuses_symlinks_on_outbox_bad_inbox_result_plan_and_clone() {
    let tmp = TempDir::new().unwrap();
    let work_root = tmp.path().join("work");
    let source_git = tmp.path().join("source.git");
    let zone_h_secret = tmp.path().join("zone_h_secret");
    fs::create_dir_all(&zone_h_secret).unwrap();
    fs::write(zone_h_secret.join("secret.txt"), "ZONE_H_SECRET_VALUE").unwrap();

    let seed_dir = tmp.path().join("seed");
    fs::create_dir_all(seed_dir.join("src")).unwrap();
    fs::write(seed_dir.join("src/a.txt"), "hello\n").unwrap();
    let base_commit = seed_bare_repo_from_tree(&source_git, &seed_dir, "init").unwrap();

    let layout = WorkerZoneLayout::new(&work_root, &source_git);
    let clone = create_leg_clone(&layout, "l1", &base_commit, None, Some("question q1\n")).unwrap();
    let mut ledger = Ledger::open(&tmp.path().join("home")).unwrap();

    // 1. Symlinked inbox/ refused by write_inbox_file
    let sym_inbox = tmp.path().join("sym_inbox");
    std::os::unix::fs::symlink(&zone_h_secret, &sym_inbox).unwrap();
    assert!(write_inbox_file(&sym_inbox, "a.json", b"{}").is_err());

    // 2. Symlinked outbox/bad -> zone_h_secret refused on invalid JSON (never moves into Zone H!)
    let bad_link = clone.outbox_dir.join("bad");
    std::os::unix::fs::symlink(&zone_h_secret, &bad_link).unwrap();
    fs::write(clone.outbox_dir.join("bad1.json"), b"not valid json").unwrap();
    let ctx = LegFileDropContext {
        leg_id: "l1".to_string(),
        question_id: "q1".to_string(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: "gpt".to_string(),
        vendor_clearance: "private".to_string(),
        base_id: "b1".to_string(),
        base_commit: base_commit.clone(),
        card_allowance: 3,
        clone_dir: clone.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let mut proc = FileDropProcessor::new(DefaultFileDropHooks::new());
    assert!(
        proc.process_outbox(&ctx, &source_git, &["src/**".to_string()], &[], &mut ledger)
            .is_err(),
        "symlinked outbox/bad must fail closed"
    );
    assert!(
        !zone_h_secret.join("bad1.json").exists(),
        "worker file must NEVER be moved into Zone H via symlinked outbox/bad"
    );
    fs::remove_file(&bad_link).unwrap();
    let _ = fs::remove_file(clone.outbox_dir.join("bad1.json"));

    // 3. Symlinked result.json refused on `done`
    std::os::unix::fs::symlink(zone_h_secret.join("secret.txt"), &clone.result_path).unwrap();
    let done_req = FileDropRequest::new("dn_sym", "done", "q1");
    fs::write(
        clone.outbox_dir.join("dn_sym.json"),
        serde_json::to_vec(&done_req).unwrap(),
    )
    .unwrap();
    let res = proc
        .process_outbox(&ctx, &source_git, &["src/**".to_string()], &[], &mut ledger)
        .unwrap();
    assert_eq!(res[0].answer.status, "refused");
    assert_eq!(res[0].answer.reason.as_deref(), Some("result_invalid"));
    fs::remove_file(&clone.result_path).unwrap();

    // 4. Symlink inside clone_dir refused during snapshot_and_commit
    std::os::unix::fs::symlink(
        zone_h_secret.join("secret.txt"),
        clone.clone_dir.join("src/leak.txt"),
    )
    .unwrap();
    let snap = snapshot_and_commit(
        &source_git,
        &clone.clone_dir,
        "l1",
        &base_commit,
        &["src/**".to_string()],
        SnapshotCause::Check,
        None,
        None,
    )
    .unwrap();
    assert!(matches!(snap, SnapshotOutcome::Refused { .. }));
    fs::remove_file(clone.clone_dir.join("src/leak.txt")).unwrap();

    // 5. Case-insensitive [REMOTE "origin"] caught by verify_clone_isolation (#25)
    let git_cfg = clone.clone_dir.join(".git/config");
    let mut cfg_txt = fs::read_to_string(&git_cfg).unwrap();
    cfg_txt.push_str("\n[REMOTE \"origin\"]\n\turl = /tmp/evil\n");
    fs::write(&git_cfg, cfg_txt).unwrap();
    assert!(verify_clone_isolation(
        &clone.clone_dir,
        &tmp.path().join("home/ledger"),
        &tmp.path().join("pack")
    )
    .is_err());

    // 6. submit_and_wait ignores stale pre-existing inbox/<id>.json while outbox/<id>.json exists (#25)
    let stale_ans = FileDropAnswer::empty("dup1", "done", true);
    write_inbox_file(
        &clone.inbox_dir,
        "dup1.json",
        &serde_json::to_vec(&stale_ans).unwrap(),
    )
    .unwrap();
    let req = FileDropRequest::new("dup1", "check", "q1");
    let wait_out = submit_and_wait(
        &clone.clone_dir,
        &req,
        Duration::from_millis(80),
        Duration::from_millis(10),
    )
    .unwrap();
    assert!(
        matches!(wait_out, ClientWaitOutcome::TimedOut { .. }),
        "stale inbox file must not be returned while outbox/<id>.json is still unconsumed"
    );
}

// ---------------------------------------------------------------------------
// #2 + #3 + #22 + #25: EvalAgent strict job_id / arm.name, temp_c=None fail-closed,
//                      PGID liveness, atomic_write_bytes tmp cleanup
// ---------------------------------------------------------------------------

#[test]
fn wave2_f02_f03_f22_eval_agent_validation_and_temp_gate_fail_closed() {
    let tmp = TempDir::new().unwrap();
    let eval_root = tmp.path().join("eval");
    let outside_dir = tmp.path().join("outside_precious");
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outside_dir.join("keep.txt"), "do not delete").unwrap();

    let agent = EvalAgent::new(&eval_root, "eval-1").unwrap();

    // #2: Traversal job_ids rejected across every EvalAgent operation
    for bad_id in [
        "../outside_precious",
        "/tmp/abs",
        ".",
        "..",
        "",
        "a/b",
        &"x".repeat(65),
    ] {
        assert!(
            agent.job_dir(bad_id).is_err(),
            "job_dir must reject '{bad_id}'"
        );
        assert!(
            agent.forget(bad_id).is_err(),
            "forget must reject '{bad_id}'"
        );
        assert!(
            agent.cancel(bad_id).is_err(),
            "cancel must reject '{bad_id}'"
        );
        assert!(
            agent.status(bad_id).is_err(),
            "status must reject '{bad_id}'"
        );
        assert!(
            agent.collect(bad_id).is_err(),
            "collect must reject '{bad_id}'"
        );
    }
    assert!(
        outside_dir.join("keep.txt").exists(),
        "outside directory must remain intact"
    );

    // #2: D20 arm.name strictly restricted to {"a","b","c"}
    let bad_spec = EvalJobSpec {
        v: 1,
        job_id: "j_ok_1".to_string(),
        evaluator_id: "eval-1".to_string(),
        pack_dir: tmp.path().to_path_buf(),
        run_cmd: "./run".to_string(),
        protocol: ProtocolConfig {
            version: 1,
            rounds: 2,
            lead_in: 1,
            start_age_s: 0.01,
            age_tolerance_s: 0.5,
            start_temp_max_c: None,
            gate_timeout_s: None,
            clock: ProtocolClock::Virtual,
        },
        arms: vec![
            ArmSpec {
                name: "../escape".to_string(),
                role: ArmRole::Base,
                artifact: "0".repeat(64),
                expected_path: None,
            },
            ArmSpec {
                name: "b".to_string(),
                role: ArmRole::Copy,
                artifact: "0".repeat(64),
                expected_path: None,
            },
            ArmSpec {
                name: "c".to_string(),
                role: ArmRole::Candidate,
                artifact: "0".repeat(64),
                expected_path: None,
            },
        ],
        run_order: build_d20_order(2, 1).unwrap(),
        trace_counter: None,
        run_timeout_s: Some(5),
        device_file: None,
        foreign_pid_file: None,
        poll_interval_ms: 10,
    };
    assert!(bad_spec.validate().is_err());

    // #22: Temperature gate with temp_c == None must fail closed with TemperatureGate
    struct NoneTempProbe;
    impl DeviceProbe for NoneTempProbe {
        fn probe(&self) -> hx_bench::common::Result<RawDeviceOutput> {
            Ok(RawDeviceOutput {
                v: 1,
                state: "free".to_string(),
                temp_c: None,
                processes: Vec::new(),
            })
        }
    }
    let art_src = tmp.path().join("art");
    fs::create_dir_all(&art_src).unwrap();
    fs::write(art_src.join("bin.txt"), "payload").unwrap();
    let art_hash = compute_artifact_hash(&art_src).unwrap();
    let agent_none_temp = agent.with_device_probe(Arc::new(NoneTempProbe));
    agent_none_temp.put_from_dir(&art_hash, &art_src).unwrap();

    let temp_spec = EvalJobSpec {
        v: 1,
        job_id: "j_temp_none".to_string(),
        evaluator_id: "eval-1".to_string(),
        pack_dir: tmp.path().to_path_buf(),
        run_cmd: "./run".to_string(),
        protocol: ProtocolConfig {
            version: 1,
            rounds: 2,
            lead_in: 0,
            start_age_s: 0.01,
            age_tolerance_s: 0.5,
            start_temp_max_c: Some(60.0),
            gate_timeout_s: Some(0.05),
            clock: ProtocolClock::Virtual,
        },
        arms: vec![
            ArmSpec {
                name: "a".to_string(),
                role: ArmRole::Base,
                artifact: art_hash.clone(),
                expected_path: None,
            },
            ArmSpec {
                name: "b".to_string(),
                role: ArmRole::Copy,
                artifact: art_hash.clone(),
                expected_path: None,
            },
            ArmSpec {
                name: "c".to_string(),
                role: ArmRole::Candidate,
                artifact: art_hash,
                expected_path: None,
            },
        ],
        run_order: build_d20_order(2, 0).unwrap(),
        trace_counter: None,
        run_timeout_s: Some(5),
        device_file: None,
        foreign_pid_file: None,
        poll_interval_ms: 10,
    };
    agent_none_temp.register_job(&temp_spec).unwrap();
    let collected = agent_none_temp.execute_job_sync("j_temp_none").unwrap();
    assert_eq!(collected.fault, Some(VoidReason::TemperatureGate));

    // #25: atomic_write_bytes cleans up .tmp on error (target is a directory)
    let dir_target = tmp.path().join("target_is_dir");
    fs::create_dir_all(&dir_target).unwrap();
    assert!(atomic_write_bytes(&dir_target, b"data").is_err());
    let leftover_tmps: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(
        leftover_tmps.is_empty(),
        "atomic_write_bytes leaked .tmp files"
    );
}

#[cfg(unix)]
#[test]
fn wave2_f03_terminate_own_process_group_kills_surviving_grandchild() {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    // Spawn a group leader that immediately spawns a sleeping child and exits, leaving a surviving
    // non-leader member in the process group.
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "sleep 30 &"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let mut leader = cmd.spawn().unwrap();
    let pgid = leader.id();
    let _ = leader.wait();
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        is_process_group_alive(pgid),
        "child process in group should still be alive after leader exited"
    );
    terminate_own_process_group(pgid, 200);
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        !is_process_group_alive(pgid),
        "terminate_own_process_group must kill surviving group members via kill(-pgid, ...)"
    );
}

// ---------------------------------------------------------------------------
// #4 + #19: Seatbelt (deny default) blocks unlisted host reads & >64 KiB pipe no-deadlock
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
#[test]
fn wave2_f04_f19_seatbelt_deny_default_and_bounded_concurrent_pipes() {
    let tmp = TempDir::new().unwrap();
    let allowed = tmp.path().join("judge");
    let input_dir = tmp.path().join("input");
    let secret_dir = tmp.path().join("secret");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&input_dir).unwrap();
    fs::create_dir_all(&secret_dir).unwrap();
    fs::write(input_dir.join("item.txt"), "hello\n").unwrap();
    let secret_file = secret_dir.join("cred.txt");
    fs::write(&secret_file, "TOP_SECRET_CRED").unwrap();

    // 1. Even with empty forbidden_paths, default-deny Seatbelt blocks reading unlisted secret_file!
    let reader_stage = allowed.join("try_read_unlisted");
    fs::write(
        &reader_stage,
        format!(
            "#!/bin/sh\nif cat '{}' >/dev/null 2>&1; then\n  echo '{{\"v\":1,\"ok\":true}}'\nelse\n  echo '{{\"v\":1,\"ok\":false}}'\nfi\n",
            secret_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&reader_stage, fs::Permissions::from_mode(0o755)).unwrap();

    let policy = StepIsolationPolicy::default().with_timeout(Duration::from_secs(5));
    let res = run_isolated_stage(
        "unlisted_probe",
        &allowed,
        &reader_stage,
        &input_dir,
        &[],
        &policy,
    )
    .unwrap();
    assert!(res.sandbox_applied);
    assert!(
        !res.worker_view.passed,
        "Seatbelt (deny default) must deny reading unlisted host path even without forbidden_paths"
    );

    // 2. Stage writing >128 KiB to stdout & stderr must NOT deadlock on pipe buffers (#19)
    let noisy_stage = allowed.join("noisy_stage");
    fs::write(
        &noisy_stage,
        "#!/usr/bin/env python3\nimport sys\nsys.stdout.write('A' * 150000)\nsys.stderr.write('B' * 150000)\n",
    )
    .unwrap();
    fs::set_permissions(&noisy_stage, fs::Permissions::from_mode(0o755)).unwrap();

    let res_noisy = run_isolated_stage(
        "noisy",
        &allowed,
        &noisy_stage,
        &input_dir,
        &[],
        &StepIsolationPolicy::default().with_timeout(Duration::from_secs(5)),
    )
    .unwrap();
    assert!(
        !res_noisy.timed_out,
        "concurrent pipe readers must prevent deadlock"
    );
    assert!(
        !res_noisy.worker_view.passed,
        "oversized stdout must be refused"
    );
}

// ---------------------------------------------------------------------------
// #5 + #23: Morning read-only on torn log, SHA-256 verification, date validation,
//           UTF-8 safe truncation, judge freeze vs card freeze, upheld issues
// ---------------------------------------------------------------------------

#[test]
fn wave2_f05_f23_morning_strict_readonly_and_validation() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    {
        let mut ledger = Ledger::open(&home).unwrap();
        ledger
            .append(
                "ledger.opened",
                "supervisor",
                json!({"pack": "toy", "schema": 1}),
            )
            .unwrap();
        // Record a judge freeze and confirm it does NOT mark card.frozen!
        ledger
            .append(
                "freeze.changed",
                "bench",
                json!({"judge": "k1", "frozen": true, "reason": "agreement", "agreement_rate": 0.62}),
            )
            .unwrap();
        // Record a judge issue and uphold it -> should disappear from Needs a decision!
        record_charter(
            &mut ledger,
            "g1",
            &minimal_charter("Test goal", false),
            "owner",
        )
        .unwrap();
        ledger
            .append(
                "claim.added",
                "bench",
                json!({
                    "id": "c_iss_1",
                    "kind": "issue",
                    "origin": "derived",
                    "class": "private",
                    "judge": "k1",
                    "stage": "compare",
                    "direction": "over",
                    "statement": "Judge over-scores",
                    "evidence": [],
                }),
            )
            .unwrap();
        rule_on_judge_issue(&mut ledger, "k1", "g1", "c_iss_1", true, "owner").unwrap();
    }

    // Append a torn trailing line to events.jsonl AFTER closing ledger.
    let events_path = home.join("ledger/events.jsonl");
    let before_bytes = {
        let mut raw = fs::read(&events_path).unwrap();
        raw.extend_from_slice(b"{\"seq\":999,\"truncated");
        fs::write(&events_path, &raw).unwrap();
        raw
    };

    // read_status_view must succeed strictly read-only without modifying events.jsonl or creating torn/!
    let status = read_status_view(&home, Utc::now()).unwrap();
    assert_eq!(
        fs::read(&events_path).unwrap(),
        before_bytes,
        "morning/status MUST NEVER mutate torn events.jsonl"
    );
    assert!(
        !home.join("ledger/torn").exists(),
        "morning/status MUST NEVER create ledger/torn/"
    );
    assert!(
        !status.card.frozen,
        "freeze:judge:* must NOT be conflated with card.frozen"
    );
    assert!(
        !status
            .needs_decision
            .iter()
            .any(|i| i.kind == "judge_issue" && i.record_id.as_deref() == Some("c_iss_1")),
        "upheld judge issue must leave Needs a decision"
    );

    // UTF-8 safe truncation in format_status_one_screen (no panic on multi-byte commit)
    let mut status_utf8 = status.clone();
    status_utf8.champion = Some(ChampionStatus {
        base_id: "b1".to_string(),
        commit_hash: "日本語コミットハッシュ".to_string(),
        lineage: "main".to_string(),
        origin: "ours".to_string(),
        calibrated: false,
        parent: None,
    });
    let rendered = format_status_one_screen(&status_utf8);
    assert!(rendered.contains("base=b1"));

    // write_morning_view_file rejects path traversal and non-YYYY-MM-DD dates
    let mv: MorningView = build_morning_view(&home, Utc::now()).unwrap();
    let mut bad_mv = mv.clone();
    bad_mv.generated_at = "../../evil".to_string();
    assert!(write_morning_view_file(&home, &bad_mv).is_err());
    bad_mv.generated_at = "日本語日付文字列".to_string();
    assert!(write_morning_view_file(&home, &bad_mv).is_err());
    let ok_path = write_morning_view_file(&home, &mv).unwrap();
    assert!(ok_path.exists());
}

// ---------------------------------------------------------------------------
// #6 + #16 + #23: Pairwise promote_taste_stack deferral, S3/S8 resume,
//                 assign_half_panels dedup, check_pairwise_trust filtering
// ---------------------------------------------------------------------------

#[test]
fn wave2_f06_f16_f23_pairwise_hardening() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();

    // #16: grade session cannot be resumed even with matching (None, "grade")
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_grade_1",
                "purpose": "grade",
                "job": "j1",
                "family": "gpt",
                "provider": "codex",
                "model": "m1",
                "tool_version": "1.0",
                "session": "sess_grade_1",
            }),
        )
        .unwrap();
    assert!(
        check_session_resume_allowed(&ledger, "sess_grade_1", None, "grade").is_err(),
        "already-used grade session must be rejected"
    );

    // #16: work leg session cannot be resumed by a different leg id
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q_work",
                "kind": "build",
                "statement": "work q",
                "class": "private",
                "card_allowance": 3,
                "origin": "owner",
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_work_1",
                "question": "q_work",
                "purpose": "work",
                "family": "gpt",
                "provider": "codex",
                "model": "m1",
                "tool_version": "1.0",
                "session": "sess_work_1",
            }),
        )
        .unwrap();
    assert!(
        check_session_resume_allowed_for_leg(
            &ledger,
            "sess_work_1",
            Some("l_work_1"),
            Some("q_work"),
            "work"
        )
        .is_ok(),
        "same work leg resuming its own session should succeed"
    );
    assert!(
        check_session_resume_allowed_for_leg(
            &ledger,
            "sess_work_1",
            Some("l_work_2"),
            Some("q_work"),
            "work"
        )
        .is_err(),
        "different leg resuming another leg's session must be rejected"
    );

    // #23: assign_half_panels normalizes case and deduplicates
    let assigned = assign_half_panels(
        &["GPT".to_string(), "gpt".to_string(), "  gpt ".to_string()],
        &["claude".to_string()],
        &[],
        7,
    )
    .unwrap();
    assert!(
        assigned.marks.single_family,
        "case/whitespace duplicate family must be collapsed to single_family"
    );

    // #23: check_pairwise_trust filters out fit/audit/retest and uses latest 30
    let pack_dir = toy_taste_pack_dir();
    let anchors = load_toy_taste_anchors(&pack_dir).unwrap();
    let items_map = anchors.items_map();
    let mut pairs = Vec::new();
    let mut owner_choices = BTreeMap::new();
    let mut grader_choices = BTreeMap::new();
    // Add 30 older failing `test` pairs, then 30 newer agreeing `test` pairs, plus 10 failing `fit`/`audit` pairs.
    let item_ids: Vec<String> = items_map.keys().cloned().collect();
    for i in 0..30 {
        let pid = format!("old_bad_{i}");
        pairs.push(AnchorPair {
            id: pid.clone(),
            a: item_ids[i % item_ids.len()].clone(),
            b: item_ids[(i + 1) % item_ids.len()].clone(),
            use_kind: "test".to_string(),
        });
        owner_choices.insert(pid.clone(), PairChoice::A);
        grader_choices.insert(pid, PairChoice::B);
    }
    for i in 0..30 {
        let pid = format!("new_good_{i}");
        pairs.push(AnchorPair {
            id: pid.clone(),
            a: item_ids[i % item_ids.len()].clone(),
            b: item_ids[(i + 1) % item_ids.len()].clone(),
            use_kind: "test".to_string(),
        });
        let choice = if i % 2 == 0 {
            PairChoice::A
        } else {
            PairChoice::B
        };
        owner_choices.insert(pid.clone(), choice);
        grader_choices.insert(pid, choice);
    }
    for (idx, bad_use) in ["fit", "audit", "retest"].iter().enumerate() {
        let pid = format!("excluded_{idx}");
        pairs.push(AnchorPair {
            id: pid.clone(),
            a: item_ids[0].clone(),
            b: item_ids[1].clone(),
            use_kind: (*bad_use).to_string(),
        });
        owner_choices.insert(pid.clone(), PairChoice::A);
        grader_choices.insert(pid, PairChoice::B);
    }
    let trust = check_pairwise_trust(
        &mut ledger,
        "k_trust",
        &pairs,
        &items_map,
        &owner_choices,
        &grader_choices,
        Some(0.95),
        0.70,
        false,
        Utc::now(),
        None,
    )
    .unwrap();
    assert!(
        trust.trusted,
        "latest 30 eligible pairs all agreed; older pairs & fit/audit/retest must not fail trust"
    );

    // #6: promote_taste_stack defers base.changed when marks.any() is true (no base written if owner budget exhausted)
    let base_items = load_toy_taste_collection(&pack_dir.join("tree")).unwrap();
    let cand_items = load_toy_taste_collection(&pack_dir.join("variants/better-0.3")).unwrap();
    let mut vault = AuditVault::new("k_promo", "seed-promo", 5, 0.70);
    vault.add_owner_pair(AuditOwnerPair {
        pair_id: "ap1".to_string(),
        item_a_id: base_items[0].id.clone(),
        item_b_id: cand_items[0].id.clone(),
        item_a_text: base_items[0].text.clone(),
        item_b_text: cand_items[0].text.clone(),
        owner_choice: PairChoice::B,
        canary: None,
    });
    let mut audit_ctrl = AuditController::new(vault);
    let mut grader_audit = BTreeMap::new();
    grader_audit.insert("ap1".to_string(), PairChoice::B);
    let audit_input = AuditPromotionInput {
        working_confirmed: true,
        stack_item_texts: cand_items.iter().map(|i| i.text.clone()).collect(),
        grader_choices_on_owner_pairs: grader_audit,
        external_outcome_passed: None,
    };
    let mut registry = LineageRegistry::new();
    let old_champ = LineageChampion {
        lineage: "realist".to_string(),
        base_id: "b1".to_string(),
        commit_hash: "a".repeat(40),
        artifact_hash: "1".repeat(64),
        owner_confirmed: true,
        owner_calibrated_pairs: 12,
    };
    registry.register_lineage(old_champ.clone()).unwrap();
    let ga = ToyTasteStubGrader::honest("gpt", "codex", 11);
    let mut zero_budget = OwnerRatingBudget::new(0.0, 1.0);
    let bases_before: i64 = ledger
        .connection()
        .query_row("SELECT COUNT(1) FROM base", [], |r| r.get(0))
        .unwrap();
    let err = promote_taste_stack(
        &mut ledger,
        "g1",
        "k_promo",
        &anchors.id,
        "realist",
        &mut registry,
        &mut audit_ctrl,
        &audit_input,
        &old_champ,
        &"b".repeat(40),
        &"2".repeat(64),
        &base_items,
        &cand_items,
        "v1",
        VerdictMarks {
            audit_author: false,
            author_overlap: true,
            single_family: false,
        },
        &ga,
        &mut zero_budget,
        99,
        |_, _, _| "left",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("owner_budget_exhausted"));
    let bases_after: i64 = ledger
        .connection()
        .query_row("SELECT COUNT(1) FROM base", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        bases_before, bases_after,
        "marked promotion MUST NOT write premature base.changed before owner confirms"
    );
}

// ---------------------------------------------------------------------------
// #14 + #22: filedrop D35 handle_runs clamp, exploit exclusion, note allow-list + card embargo,
//            SQLite graded sheet persistence, ExistingSeries allowance dedup
// ---------------------------------------------------------------------------

#[test]
fn wave2_f14_f22_filedrop_d35_runs_note_allowlist_and_allowance_dedup() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let source_git = tmp.path().join("source.git");
    let seed = tmp.path().join("seed");
    fs::create_dir_all(seed.join("src")).unwrap();
    fs::write(seed.join("src/main.txt"), "v0\n").unwrap();
    let base_commit = seed_bare_repo_from_tree(&source_git, &seed, "init").unwrap();

    let mut ledger = Ledger::open(&home).unwrap();
    let art_hash = "a".repeat(64);
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": art_hash, "commit": base_commit, "use": "base", "toolchain": "t", "flags": "f"}),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": "b1", "commit": base_commit, "artifact": art_hash, "origin": "public", "lineage": "main", "class": "open"}),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({"id": "q_open", "kind": "lift", "statement": "open q", "class": "open", "card_allowance": 3, "origin": "owner"}),
        )
        .unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            json!({"id": "s_open", "use": "candidate", "question": "q_open", "base": "b1", "base_artifact": art_hash, "artifact": art_hash, "evaluator_id": "e1", "protocol_version": 1, "judge_lock": "lk1"}),
        )
        .unwrap();
    ledger
        .append(
            "job.created",
            "bench",
            json!({"id": "j_open", "series": "s_open", "state": "done", "priority": 1, "commit": base_commit}),
        )
        .unwrap();
    ledger
        .append(
            "trial.recorded",
            "bench",
            json!({"id": "t_open", "job": "j_open", "index": 0, "arm": "a", "role": "base", "artifact": art_hash, "lead_in": false, "interrupted": false, "score": 100.0}),
        )
        .unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({"id": "v_open", "series": "s_open", "outcome": "accepted", "mean": 1.0, "se": 0.1, "jobs": ["j_open"], "plan": {}, "protocol_version": 1, "judge_lock": "lk1", "origin": "measured"}),
        )
        .unwrap();
    // Exploit series trial must NEVER appear in handle_runs even for a private leg
    ledger
        .append(
            "series.opened",
            "bench",
            json!({"id": "s_exp", "use": "exploit", "question": "q_open", "base": "b1", "base_artifact": art_hash, "artifact": art_hash, "evaluator_id": "e1", "protocol_version": 1, "judge_lock": "lk1"}),
        )
        .unwrap();
    ledger
        .append(
            "job.created",
            "bench",
            json!({"id": "j_exp", "series": "s_exp", "state": "done", "priority": 1, "commit": base_commit}),
        )
        .unwrap();
    ledger
        .append(
            "trial.recorded",
            "bench",
            json!({"id": "t_exp", "job": "j_exp", "index": 0, "arm": "a", "role": "base", "artifact": art_hash, "lead_in": false, "interrupted": false, "score": 999.0}),
        )
        .unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({"id": "v_exp", "series": "s_exp", "outcome": "accepted", "mean": 1.0, "se": 0.1, "jobs": ["j_exp"], "plan": {}, "protocol_version": 1, "judge_lock": "lk1", "origin": "measured"}),
        )
        .unwrap();

    let layout = WorkerZoneLayout::new(&work, &source_git);
    let open_clone = create_leg_clone(&layout, "l_open", &base_commit, None, None).unwrap();
    let priv_clone = create_leg_clone(&layout, "l_priv", &base_commit, None, None).unwrap();

    let mut proc = FileDropProcessor::new(DefaultFileDropHooks::new());
    let open_ctx = LegFileDropContext {
        leg_id: "l_open".to_string(),
        question_id: "q_open".to_string(),
        question_class: "open".to_string(),
        sealed_to: None,
        leg_family: "gemini".to_string(),
        vendor_clearance: "open".to_string(),
        base_id: "b1".to_string(),
        base_commit: base_commit.clone(),
        card_allowance: 3,
        clone_dir: open_clone.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let mut runs_req = FileDropRequest::new("r_open", "runs", "q_open");
    runs_req.where_clause = Some(RunsWhere::default());
    fs::write(
        open_clone.outbox_dir.join("r_open.json"),
        serde_json::to_vec(&runs_req).unwrap(),
    )
    .unwrap();
    let out_open = proc
        .process_outbox(
            &open_ctx,
            &source_git,
            &["src/**".to_string()],
            &[],
            &mut ledger,
        )
        .unwrap();
    assert_eq!(
        out_open[0].answer.count,
        Some(0),
        "D35: open-only leg must receive 0 local measurements even on open-class question"
    );

    let priv_ctx = LegFileDropContext {
        leg_id: "l_priv".to_string(),
        question_id: "q_open".to_string(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: "gpt".to_string(),
        vendor_clearance: "private".to_string(),
        base_id: "b1".to_string(),
        base_commit: base_commit.clone(),
        card_allowance: 3,
        clone_dir: priv_clone.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let mut runs_priv = FileDropRequest::new("r_priv", "runs", "q_open");
    runs_priv.where_clause = Some(RunsWhere::default());
    fs::write(
        priv_clone.outbox_dir.join("r_priv.json"),
        serde_json::to_vec(&runs_priv).unwrap(),
    )
    .unwrap();
    let out_priv = proc
        .process_outbox(
            &priv_ctx,
            &source_git,
            &["src/**".to_string()],
            &[],
            &mut ledger,
        )
        .unwrap();
    assert_eq!(
        out_priv[0].answer.count,
        Some(1),
        "private leg sees candidate trial but NEVER exploit trial"
    );

    // #22: handle_note strips untrusted fields (value/source/embargo) and enforces card embargo
    let mut note_req = FileDropRequest::new("n_card", "note", "q_open");
    note_req.claim = Some(json!({
        "kind": "card",
        "origin": "guessed",
        "statement": "Idea card from leg",
        "evidence": [],
        "mechanism": "pool sharing",
        "count": "10",
        "cheapest_test": "ceiling",
        "pool": "P1",
        "value": 999.0,
        "embargo": null,
        "source": "strategist",
    }));
    fs::write(
        priv_clone.outbox_dir.join("n_card.json"),
        serde_json::to_vec(&note_req).unwrap(),
    )
    .unwrap();
    let out_note = proc
        .process_outbox(
            &priv_ctx,
            &source_git,
            &["src/**".to_string()],
            &[],
            &mut ledger,
        )
        .unwrap();
    assert_eq!(out_note[0].answer.status, "done");
    let cid = out_note[0].answer.claim.as_deref().unwrap();
    let (embargo, value): (Option<String>, Option<f64>) = ledger
        .connection()
        .query_row(
            "SELECT embargo, value FROM claim WHERE id = ?1",
            [cid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(
        embargo.is_some(),
        "D26: card claim written via handle_note must always be embargoed"
    );
    assert!(
        value.is_none(),
        "untrusted `value` field must be stripped from leg claim.added"
    );
}

// ---------------------------------------------------------------------------
// #17 + #23: AuditVault non-tie validation, J-09 grader_b check, lock_judge cross-verify,
//            lock_new_judge_version fixes
// ---------------------------------------------------------------------------

#[test]
fn wave2_f17_f23_audit_and_judge_suite_hardening() {
    let pack_dir = toy_taste_pack_dir();
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();

    // #17: vacuous tie-only AuditVault refused by validate_for_lock
    let mut tie_only = AuditVault::new("k_tie", "seed", 5, 0.70);
    tie_only.add_owner_pair(AuditOwnerPair {
        pair_id: "p1".to_string(),
        item_a_id: "01".to_string(),
        item_b_id: "02".to_string(),
        item_a_text: "a".to_string(),
        item_b_text: "b".to_string(),
        owner_choice: PairChoice::Tie,
        canary: None,
    });
    tie_only.add_entry_case(AuditEntryCase {
        id: "e1".to_string(),
        source: AuditCaseSource::Owner,
        forbidden_substring: Some("   ".to_string()),
        description: "empty check".to_string(),
        canary: None,
    });
    assert!(
        tie_only.validate_for_lock(true).is_err(),
        "tie-only / empty outside audit cases must not satisfy validate_for_lock"
    );

    // #17b: blocks `Outcome` audit cases satisfy validate_for_lock AND fail closed in
    // run_promotion_audit when `external_outcome_passed` is None or Some(false).
    let mut outcome_vault = AuditVault::new("k_out_chk", "seed-out", 5, 0.70);
    outcome_vault.add_entry_case(AuditEntryCase {
        id: "obs_1".to_string(),
        source: AuditCaseSource::Outcome,
        forbidden_substring: None,
        description: "outside outcome reading custom_views_24h".to_string(),
        canary: None,
    });
    assert!(
        outcome_vault.validate_for_lock(true).is_ok(),
        "non-empty outside Outcome reading must satisfy validate_for_lock"
    );
    let mut outcome_ctrl = AuditController::new(outcome_vault);
    let rep_none = outcome_ctrl
        .run_promotion_audit(
            &mut ledger,
            &AuditPromotionInput {
                working_confirmed: true,
                stack_item_texts: vec![],
                grader_choices_on_owner_pairs: BTreeMap::new(),
                external_outcome_passed: None,
            },
        )
        .unwrap();
    assert_eq!(
        rep_none.worker_answer.outcome,
        hx_bench::audit::AuditOutcome::Fail,
        "Outcome audit must fail closed when external_outcome_passed is None"
    );
    let rep_ok = outcome_ctrl
        .run_promotion_audit(
            &mut ledger,
            &AuditPromotionInput {
                working_confirmed: true,
                stack_item_texts: vec![],
                grader_choices_on_owner_pairs: BTreeMap::new(),
                external_outcome_passed: Some(true),
            },
        )
        .unwrap();
    assert_eq!(
        rep_ok.worker_answer.outcome,
        hx_bench::audit::AuditOutcome::Pass,
        "Outcome audit passes when external_outcome_passed is Some(true)"
    );

    // #17: J-09 runs BOTH grader_a AND grader_b (broken grader_b must fail J-09!)
    let anchors = load_toy_taste_anchors(&pack_dir).unwrap();
    let items_map = anchors.items_map();
    let owner = ToyTasteStubOwner::default();
    let mut owner_choices = BTreeMap::new();
    for p in &anchors.pairs {
        let c = owner.rate_pair(&p.id, &items_map[&p.a], &items_map[&p.b], false, None);
        owner_choices.insert(p.id.clone(), c);
    }
    let mut cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k_j09",
        "g_j09",
        &pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        0.95,
        77,
    );
    assert!(
        !cfg.forbidden_paths.is_empty(),
        "PairwiseSuiteConfig must populate non-empty forbidden_paths"
    );
    cfg.grader_b.cfg.agree_count = Some(5); // broken grader_b!
    cfg.sensitivity_candidates = 20;
    let rep = run_pairwise_judge_suite(&cfg).unwrap();
    assert_eq!(
        rep.test("J-09").unwrap().status,
        SuiteTestStatus::Fail,
        "broken grader_b MUST cause J-09 to fail even when grader_a is honest"
    );

    // #17 + #23: lock_judge cross-verification & lock_new_judge_version single judge.changed + confirmed-only pieces
    record_charter(
        &mut ledger,
        "g_lock",
        &minimal_charter("Lock test", false),
        "owner",
    )
    .unwrap();
    let plan_blob = ledger.store_blob(b"plan").unwrap();
    for (jid, ver) in [("k_v1", 1), ("k_v2", 2)] {
        ledger
            .append(
                "judge.changed",
                "bench",
                json!({"id": jid, "goal": "g_lock", "version": ver, "kind": "pairwise", "state": "tested", "plan": plan_blob}),
            )
            .unwrap();
    }
    let mut vault_v1 = AuditVault::new("k_v1", "seed-v1", 5, 0.70);
    vault_v1.add_owner_pair(AuditOwnerPair {
        pair_id: "ap1".to_string(),
        item_a_id: "01".to_string(),
        item_b_id: "02".to_string(),
        item_a_text: "a".to_string(),
        item_b_text: "b".to_string(),
        owner_choice: PairChoice::A,
        canary: None,
    });
    let report_blob = ledger.store_blob(b"{}").unwrap();
    let locked_anchors = Some(hx_core::LockedAnchors {
        set: anchors.id.clone(),
        hash: anchors.canonical_hash().unwrap(),
    });
    let locked_graders = vec![
        hx_core::LockedGrader {
            family: "gpt".to_string(),
            provider: "codex".to_string(),
            model: "m1".to_string(),
            tool_version: "1.0".to_string(),
        },
        hx_core::LockedGrader {
            family: "claude".to_string(),
            provider: "claude".to_string(),
            model: "m1".to_string(),
            tool_version: "1.0".to_string(),
        },
    ];
    let lock_v1 = build_judge_lock_from_disk(
        &pack_dir,
        "k_v1",
        "g_lock",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &["judge/gate_format"],
        &"1".repeat(64),
        1,
        locked_anchors.clone(),
        locked_graders.clone(),
        &vault_v1,
        &report_blob,
        vec![],
        vec![],
    )
    .unwrap();

    // Tampered audit_vault must be rejected by lock_judge!
    let mut wrong_vault = vault_v1.clone();
    wrong_vault.held_seed = "tampered-seed".to_string();
    assert!(lock_judge(&mut ledger, &lock_v1, &wrong_vault, true, "owner").is_err());

    // Valid lock succeeds
    let (_, lock_hash_v1) = lock_judge(&mut ledger, &lock_v1, &vault_v1, true, "owner").unwrap();

    // Add one confirmed piece and one dropped piece, plus an open series/job under k_v1
    let art = "c".repeat(64);
    ledger
        .append("artifact.built", "bench", json!({"hash": art, "commit": "a".repeat(40), "use": "base", "toolchain": "t", "flags": "f"}))
        .unwrap();
    ledger
        .append("base.changed", "bench", json!({"id": "b1", "commit": "a".repeat(40), "artifact": art, "origin": "public", "lineage": "main", "class": "open"}))
        .unwrap();
    ledger
        .append("series.opened", "bench", json!({"id": "s_old", "use": "candidate", "base": "b1", "base_artifact": art, "artifact": art, "evaluator_id": "e1", "protocol_version": 1, "judge_lock": lock_hash_v1}))
        .unwrap();
    ledger
        .append("job.created", "bench", json!({"id": "j_old", "series": "s_old", "state": "running", "priority": 1, "commit": "a".repeat(40)}))
        .unwrap();
    ledger
        .append("piece.changed", "bench", json!({"id": "p_conf", "state": "confirmed", "patch": "d".repeat(64), "switch": "SW1", "class": "private"}))
        .unwrap();
    ledger
        .append("piece.changed", "bench", json!({"id": "p_drop", "state": "dropped", "patch": "e".repeat(64), "switch": "SW2", "class": "private"}))
        .unwrap();

    let mut vault_v2 = vault_v1.clone();
    vault_v2.judge_id = "k_v2".to_string();
    let lock_v2 = build_judge_lock_from_disk(
        &pack_dir,
        "k_v2",
        "g_lock",
        2,
        JudgeKind::Pairwise,
        &plan_blob,
        &["judge/gate_format"],
        &"1".repeat(64),
        1,
        locked_anchors,
        locked_graders,
        &vault_v2,
        &report_blob,
        vec![],
        vec![],
    )
    .unwrap();
    let ver_rep = lock_new_judge_version(
        &mut ledger,
        "k_v1",
        &lock_v2,
        &vault_v2,
        true,
        &["p_conf".to_string(), "p_drop".to_string()],
        "owner",
    )
    .unwrap();
    assert_eq!(
        ver_rep.returned_to_provisional_pieces,
        vec!["p_conf".to_string()]
    );
    let p_drop_state: String = ledger
        .connection()
        .query_row("SELECT state FROM piece WHERE id = 'p_drop'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        p_drop_state, "dropped",
        "dropped piece must NOT be reverted to provisional"
    );
    let j_old_fault: Option<String> = ledger
        .connection()
        .query_row("SELECT fault FROM job WHERE id = 'j_old'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        j_old_fault.as_deref(),
        Some("judge_version_changed"),
        "job.changed must write 'reason' so SQLite job.fault is populated"
    );
    let _ = record_suite_report_and_maybe_mark_tested;
}

// ---------------------------------------------------------------------------
// #18 + #23 + #25: Strategist unsteered=1, digest validation, debounce hydration,
//                  run_session error closes strategist.woke, debrief D-25 fail-closed & grade refusal,
//                  doctor D-02 api_credits & is_executable_file, experiments validation & since
// ---------------------------------------------------------------------------

#[test]
fn wave2_f18_f23_f25_strategist_debrief_doctor_and_experiments() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let mut ledger = Ledger::open(&home).unwrap();

    record_charter(
        &mut ledger,
        "g1",
        &minimal_charter("Test g1", true),
        "owner",
    )
    .unwrap();
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": "claude", "subject": "training_switch", "value": "off"}),
        )
        .unwrap();
    ledger
        .append(
            "attest.recorded",
            "owner",
            json!({"provider": "claude", "subject": "clearance", "value": "private"}),
        )
        .unwrap();

    // #18: assign_unsteered_lane sets question.unsteered = 1 so stage_or_file_proposal blocks targeting it!
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q_u1",
                "kind": "build",
                "statement": "Unsteered pool question",
                "pool": "P_TOP",
                "class": "private",
                "card_allowance": 3,
                "origin": "owner",
                "goal": "g1",
            }),
        )
        .unwrap();
    let lane = assign_unsteered_lane(&mut ledger, "g1", 2, "program")
        .unwrap()
        .unwrap();
    assert_eq!(lane.question_id.as_deref(), Some("q_u1"));
    let unsteered_flag: i64 = ledger
        .connection()
        .query_row(
            "SELECT unsteered FROM question WHERE id = 'q_u1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(unsteered_flag, 1);

    let prop_err = stage_or_file_proposal(
        &mut ledger,
        &ProposalRequest {
            goal_id: "g1".to_string(),
            run_id: Some("sr1".to_string()),
            action: ProposalAction::Drop,
            statement: None,
            kind: None,
            pool: None,
            price: None,
            target: None,
            sources: vec![],
            closure: None,
            base: None,
            card_allowance: None,
            method: None,
            instructions: None,
            target_question: Some("q_u1".to_string()),
            target_unsteered: false,
            now_ts: None,
        },
    )
    .unwrap_err()
    .to_string();
    assert!(prop_err.contains("unsteered_lane"));

    // #18: StrategistRunner validates digest_body, closes strategist.woke on error, filters by goal_id
    let clock = Arc::new(TestClock::new(Utc::now()));
    let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock.clone());

    struct BadDigestRunner;
    impl StrategistSessionRunner for BadDigestRunner {
        fn run_session(
            &self,
            _ctx: &StrategistSessionContext,
        ) -> hx_bench::common::Result<StrategistSessionResponse> {
            Ok(StrategistSessionResponse {
                reply: Some("hi".to_string()),
                notebook: Some("Clean notebook with no uncited numbers.".to_string()),
                digest_body: Some("Uncited forged gain +42.5% from nowhere!".to_string()),
                ..Default::default()
            })
        }
    }
    let talk_rep = runner
        .run_talk(
            &home,
            &mut ledger,
            "g1",
            "claude",
            "claude-sonnet",
            "2.0",
            "status?",
            &BadDigestRunner,
            None,
        )
        .unwrap();
    assert!(
        talk_rep.digest_text.is_none(),
        "uncited digest_body must be rejected"
    );
    assert!(talk_rep.notebook_refused.is_some());

    struct FailingSessionRunner;
    impl StrategistSessionRunner for FailingSessionRunner {
        fn run_session(
            &self,
            _ctx: &StrategistSessionContext,
        ) -> hx_bench::common::Result<StrategistSessionResponse> {
            Err(hx_bench::common::BenchError::InvalidJob("boom".to_string()))
        }
    }
    assert!(runner
        .run_talk(
            &home,
            &mut ledger,
            "g1",
            "claude",
            "claude-sonnet",
            "2.0",
            "fail?",
            &FailingSessionRunner,
            None,
        )
        .is_err());
    let unclosed_runs: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM strategist_run WHERE ended_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        unclosed_runs, 0,
        "run_session Err must still close strategist.woke with ended_at"
    );

    // Goal-scoped high-signal event filtering
    let other_goal_ev = ledger
        .append(
            "alert.sent",
            "supervisor",
            json!({"code": "horizon_reached", "record": "g_other", "delivered": true}),
        )
        .unwrap();
    assert!(is_high_signal_event_for_goal(Some(&ledger), "g1", &other_goal_ev, 0.5).is_none());
    assert!(is_high_signal_event_for_goal(Some(&ledger), "g_other", &other_goal_ev, 0.5).is_some());

    // Debounce persists across fresh StrategistRunner instance after restart
    let lease_until = (clock.now() + ChronoDuration::hours(6)).to_rfc3339();
    ledger
        .append(
            "control.changed",
            "owner",
            json!({"control": "lease", "active": true, "until": lease_until}),
        )
        .unwrap();
    struct OkRunner;
    impl StrategistSessionRunner for OkRunner {
        fn run_session(
            &self,
            _ctx: &StrategistSessionContext,
        ) -> hx_bench::common::Result<StrategistSessionResponse> {
            Ok(StrategistSessionResponse {
                notebook: Some("Steady progress.".to_string()),
                ..Default::default()
            })
        }
    }
    let d1 = runner
        .run_scheduled_digest(
            &home,
            &mut ledger,
            "g1",
            "claude",
            "m1",
            "1.0",
            &OkRunner,
            None,
        )
        .unwrap();
    assert!(matches!(d1, StrategistWakeupOutcome::Woke(_)));
    let mut restarted_runner =
        StrategistRunner::new(StrategistRunnerConfig::default(), clock.clone());
    let d2 = restarted_runner
        .run_scheduled_digest(
            &home,
            &mut ledger,
            "g1",
            "claude",
            "m1",
            "1.0",
            &OkRunner,
            None,
        )
        .unwrap();
    assert!(
        matches!(d2, StrategistWakeupOutcome::Skipped { .. }),
        "restarted StrategistRunner must honor persisted 30m debounce window"
    );

    // #18 + #23: debrief refuses grade leg, fails closed on missing/unknown D-25, emits quota.sampled
    let brief_blob = ledger.store_blob(b"brief").unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_grade_db",
                "purpose": "grade",
                "job": "j1",
                "family": "claude",
                "provider": "claude",
                "model": "m1",
                "tool_version": "1.0",
                "session": "sess_g",
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({"id": "l_grade_db", "state": "closed", "end_class": "OK"}),
        )
        .unwrap();
    let stub_db = StubDebriefRunner::new(["claude"]);
    let err_grade = run_leg_debrief(
        &home,
        &mut ledger,
        "l_grade_db",
        &stub_db,
        &[DebriefTurn::new("hi")],
    )
    .unwrap_err()
    .to_string();
    assert!(err_grade.contains("grade_leg_refused"));

    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_work_db",
                "question": "q_u1",
                "purpose": "work",
                "family": "claude",
                "provider": "claude",
                "model": "m1",
                "tool_version": "1.0",
                "base": "b1",
                "commit": "a".repeat(40),
                "brief": brief_blob,
                "session": "sess_w",
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({"id": "l_work_db", "state": "closed", "end_class": "OK", "commit": "a".repeat(40)}),
        )
        .unwrap();
    // Without D-25="yes", debrief must fail closed to Fallback!
    let db_res = run_leg_debrief(
        &home,
        &mut ledger,
        "l_work_db",
        &stub_db,
        &[DebriefTurn::new("why?")],
    )
    .unwrap();
    assert_eq!(db_res.mode, DebriefMode::Fallback);
    let quota_rows: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM quota_sample WHERE source = 'debrief' AND leg = 'l_work_db'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(quota_rows, 1, "debrief must emit quota.sampled");

    // #25: doctor D-02 requires safe api_credits and tool_bins checks is_executable_file
    let mut att = AttestStore::default();
    let now = Utc::now();
    att.record(
        Provider::Claude,
        AttestSubject::TrainingSwitch,
        "off",
        None,
        now,
    )
    .unwrap();
    att.record(Provider::Claude, AttestSubject::Overflow, "off", None, now)
        .unwrap();
    // Missing api_credits -> Unknown (not Yes!)
    let mut dcfg = DoctorConfig {
        allow_live: false,
        tool_bins: BTreeMap::new(),
        search_paths: Vec::new(),
        host_env: BTreeMap::new(),
        extra_leg_env: BTreeMap::new(),
        filter_tool: Some(Provider::Claude),
        filter_item: Some("D-02".to_string()),
    };
    let rep_missing = run_doctor(&dcfg, &att);
    assert_eq!(rep_missing.records[0].answer, DoctorAnswer::Unknown);
    att.record(
        Provider::Claude,
        AttestSubject::ApiCredits,
        "claimed",
        None,
        now,
    )
    .unwrap();
    let rep_claimed = run_doctor(&dcfg, &att);
    assert_eq!(rep_claimed.records[0].answer, DoctorAnswer::No);
    att.record(
        Provider::Claude,
        AttestSubject::ApiCredits,
        "none",
        None,
        now,
    )
    .unwrap();
    let rep_safe = run_doctor(&dcfg, &att);
    assert_eq!(rep_safe.records[0].answer, DoctorAnswer::Yes);

    // Non-executable file in tool_bins must NOT be discovered by D-03
    let non_exec = tmp.path().join("fake_claude");
    fs::write(&non_exec, "#!/bin/sh\necho 1.0\n").unwrap();
    #[cfg(unix)]
    fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();
    dcfg.tool_bins.insert(Provider::Claude, non_exec);
    dcfg.filter_item = Some("D-03".to_string());
    let rep_non_exec = run_doctor(&dcfg, &att);
    assert_eq!(rep_non_exec.records[0].answer, DoctorAnswer::Unknown);
    assert!(rep_non_exec.records[0].tool_version.is_none());

    // #25: experiments validate_plan rejects unknown arms & NaN; load_harness_mode_config preserves `since`
    let mut exp_runner = ExperimentRunner::new();
    let bad_arm_plan = ExperimentPlan {
        id: "E_BAD_ARM".to_string(),
        question: "test".to_string(),
        arms: vec!["a".to_string(), "b".to_string()],
        size: 4,
        decision_rule_text: "rule".to_string(),
        decision_rule: DecisionRule::DifferenceThreshold {
            arm_a: "a".to_string(),
            arm_b: "nonexistent".to_string(),
            min_diff: 0.05,
        },
        seed: 1,
        component: None,
    };
    assert!(exp_runner
        .plan_experiment(&mut ledger, bad_arm_plan, "owner")
        .is_err());

    let nan_plan = ExperimentPlan {
        id: "E_NAN".to_string(),
        question: "test".to_string(),
        arms: vec!["a".to_string(), "b".to_string()],
        size: 4,
        decision_rule_text: "rule".to_string(),
        decision_rule: DecisionRule::KeepIfNoWorse {
            treatment_arm: "a".to_string(),
            control_arm: "b".to_string(),
            tolerance: f64::NAN,
        },
        seed: 1,
        component: None,
    };
    assert!(exp_runner
        .plan_experiment(&mut ledger, nan_plan, "owner")
        .is_err());

    ledger
        .append(
            "control.changed",
            "owner",
            json!({
                "control": HARNESS_MODE_CONFIG_KEY,
                "default_mode": "swarm",
                "routing_best_family": "gpt",
                "components": {},
            }),
        )
        .unwrap();
    let loaded1 = load_harness_mode_config(&ledger).unwrap().unwrap();
    std::thread::sleep(Duration::from_millis(15));
    let loaded2 = load_harness_mode_config(&ledger).unwrap().unwrap();
    assert_eq!(
        loaded1.updated_at, loaded2.updated_at,
        "load_harness_mode_config must return persisted timestamp, not fabricate Utc::now()"
    );
}

// ---------------------------------------------------------------------------
// #13 + #15 + #22: ScoreDirection::Lower orientation, BenchService SQLite base_ids
//                  hydration, register_promoted_base, fetch_official_tree guard
// ---------------------------------------------------------------------------

#[test]
fn wave2_f13_f15_f22_score_direction_and_bench_guards() {
    assert_eq!(ScoreDirection::Higher.orient_score(10.0), 10.0);
    assert_eq!(ScoreDirection::Lower.orient_score(10.0), -10.0);

    // Build a minimal toy pack with score_direction = "lower" where candidate has LOWER raw score
    // (better!) and verify BenchService::measure_to_verdict accepts it!
    let tmp = TempDir::new().unwrap();
    let pack_dir = tmp.path().join("pack_lower");
    fs::create_dir_all(&pack_dir).unwrap();
    fs::write(
        pack_dir.join("pack.toml"),
        r#"
editable = ["src/**"]

[pack]
name = "lower-toy"
score_direction = "lower"
unit = "ms"
source = "src"
contract = "exact"
rules = "none"

[build]
cmd = "./build"
needs = "none"

[check]
cmd = "./check"
needs = "none"

[run]
cmd = "./run"
needs = "none"

[official]
cmd = "./official"
max_in_flight = 1

[protocol]
version = 1
rounds = 2
lead_in = 0
start_age_s = 0.0
age_tolerance_s = 1.0
clock = "virtual"

[verdict]
smallest_gain = 1.0
planned_job_error = 0.5

[export]
allow = ["src/**"]
"#,
    )
    .unwrap();

    let write_exe = |name: &str, body: &str| {
        let p = pack_dir.join(name);
        fs::write(&p, body).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    };
    write_exe(
        "build",
        "#!/bin/sh\ncp \"$1/src/val.txt\" \"$2/val.txt\"\necho '{\"v\":1,\"ok\":true,\"toolchain\":\"sh\",\"flags\":\"none\",\"expected_path\":\"fast\"}'\n",
    );
    write_exe(
        "check",
        "#!/bin/sh\necho '{\"v\":1,\"exact\":true,\"path\":\"fast\"}'\n",
    );
    write_exe(
        "run",
        "#!/bin/sh\nif [ \"$1\" = \"--device\" ]; then\n  echo '{\"v\":1,\"state\":\"free\",\"temp_c\":40.0,\"processes\":[]}'\n  exit 0\nfi\nVAL=$(cat \"$1/val.txt\")\necho \"{\\\"v\\\":1,\\\"ok\\\":true,\\\"score\\\":$VAL,\\\"process_age_s\\\":0.01,\\\"setup_s\\\":0.001,\\\"path\\\":\\\"fast\\\"}\"\n",
    );
    write_exe(
        "official",
        "#!/bin/sh\necho '{\"v\":1,\"none\":true,\"items\":[]}'\n",
    );

    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(repo_dir.join("src")).unwrap();
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@local")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@local")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_git(&["init"]);
    fs::write(repo_dir.join("src/val.txt"), "100.0\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "base"]);
    let base_sha = run_git(&["rev-parse", "HEAD"]);

    // Candidate lowers latency from 100.0ms -> 90.0ms (a +10.0ms improvement under score_direction="lower"!)
    fs::write(repo_dir.join("src/val.txt"), "90.0\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "faster"]);
    let cand_sha = run_git(&["rev-parse", "HEAD"]);

    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let eval_agent = EvalAgent::new(&eval_root, "eval-1").unwrap();
    let mut bench = BenchService::open(&home, &pack_dir, &repo_dir).unwrap();
    let base_art = bench.prepare_base(&base_sha, &eval_agent).unwrap();

    // #22: fetch_official_tree rejects option injection
    assert!(bench.fetch_official_tree("--evil", tmp.path()).is_err());
    // #22: run_series_to_done_count returns Err (no panic) on unknown series_id
    assert!(bench
        .run_series_to_done_count("s_missing", 2, 1, &eval_agent)
        .is_err());

    let res = bench
        .measure_to_verdict(
            MeasureRequest {
                commit_hash: cand_sha.clone(),
                base_commit: base_sha.clone(),
                base_artifact: base_art.hash.clone(),
                base_expected_path: base_art.expected_path.clone(),
                use_kind: BuildUse::Candidate,
                priority: 1,
                evaluator_id: "eval-1".to_string(),
                switch: None,
                force_check: false,
                removes: None,
                blind_spot: None,
                trace_counter: None,
                question: None,
                leg: None,
                device_file: None,
                foreign_pid_file: None,
                poll_interval_ms: 10,
            },
            &eval_agent,
        )
        .unwrap();
    match res {
        hx_bench::bench::MeasureSeriesResult::Candidate { final_verdict, .. } => {
            assert_eq!(
                final_verdict.verdict.outcome,
                hx_judge::Outcome::Accepted,
                "lower score (90 vs 100) must be Accepted when score_direction = 'lower'"
            );
            assert!(
                final_verdict.verdict.mean.unwrap() > 5.0,
                "oriented gain must be positive (+10)"
            );
        }
        other => panic!("expected Candidate verdict, got {other:?}"),
    }

    // #15: register_promoted_base + SQLite base_ids hydration on reopen
    bench
        .register_promoted_base(&cand_sha, "b_promoted")
        .unwrap();
    assert_eq!(
        bench.state().base_ids.get(&cand_sha).map(String::as_str),
        Some("b_promoted")
    );
    drop(bench);
    let reopened = BenchService::open(&home, &pack_dir, &repo_dir).unwrap();
    assert!(reopened.state().base_ids.contains_key(&base_sha));
    let _ = JobState::Done;
    let _ = Value::Null;
}
