//! Comprehensive integration tests for M1-02, M1-03, M1-09, and M1-10:
//! - Worker clones, safe harness-side snapshots/commits, process groups, tamper guards (M1-02, M1-T01r, M1-T01s)
//! - File drop processor & `./ask` (`hx-ask`) binary, all 6 verbs, idempotence, crash recovery, card allowance (M1-03)
//! - Host faults: clock jump, network cut, lost-job reconciliation, drift freeze, disk watermark cleanup (M1-09, M1-T01n/p/q/t)
//! - Alerts dispatcher & outside `hx-heartbeat` watcher binary (M1-10, M1-T01u)

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use hx_bench::alerts::{
    emit_heartbeat, validate_record_id, AlertCode, AlertDispatchOutcome, AlertDispatcher,
    AlertPayload, FileAlertSink, HeartbeatCounts, MemoryAlertSink,
};
use hx_bench::bench::{BenchService, MeasureRequest, ReconcileAction};
use hx_bench::common::{
    build_leg_env, is_process_alive, remove_tree_force, BenchError, BuildUse, JobState,
};
use hx_bench::eval_agent::EvalAgent;
use hx_bench::filedrop::{
    update_request_answer, DefaultFileDropHooks, FileDropAnswer, FileDropProcessor,
    FileDropRequest, LegFileDropContext, MAX_REQUEST_BYTES,
};
use hx_bench::host_faults::{
    ClockJumpConfig, DirQuotaDiskProbe, DiskSpaceProbe, DiskWatermarkConfig, DiskWatermarkManager,
    FakeHostClock, FakeNetworkProbe, HostFaultCoordinator,
};
use hx_bench::worker_zone::{
    create_leg_clone, handle_leg_tamper, is_process_group_alive, read_file_at_commit,
    seed_bare_repo_from_tree, snapshot_and_commit, verify_clone_isolation, verify_write_denied,
    write_file_in_clone, ManagedProcess, SnapshotCause, SnapshotOutcome, TamperKind,
    WorkerZoneLayout,
};
use hx_core::Ledger;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn seed_toy_repo(root: &Path) -> (std::path::PathBuf, String) {
    let seed_tree = root.join("seed_tree");
    fs::create_dir_all(seed_tree.join("solver")).unwrap();
    fs::create_dir_all(seed_tree.join("tests")).unwrap();
    fs::write(seed_tree.join("solver/main.txt"), "line1=base\nline2=ok\n").unwrap();
    fs::write(seed_tree.join("tests/ref.txt"), "reference=100\n").unwrap();

    let source_git = root.join("source.git");
    let base_commit = seed_bare_repo_from_tree(&source_git, &seed_tree, "initial base").unwrap();
    (source_git, base_commit)
}

fn setup_ledger_with_question_and_leg(
    home: &Path,
    base_commit: &str,
    leg_id: &str,
    question_id: &str,
) -> Ledger {
    let mut ledger = Ledger::open(home).unwrap();
    ledger
        .append(
            "ledger.opened",
            "supervisor",
            json!({"pack": "toy", "schema": 1}),
        )
        .unwrap();
    let brief_hash = ledger.store_blob(b"# brief\n").unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "commit": base_commit,
                "use": "base",
                "toolchain": "toy-1",
                "flags": "release",
            }),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": "b1",
                "commit": base_commit,
                "artifact": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "origin": "public",
                "lineage": "main",
                "class": "open",
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": question_id,
                "kind": "build",
                "statement": "Improve solver by 1.0 unit",
                "pool": "P",
                "class": "private",
                "card_allowance": 3,
                "origin": "owner",
                "base": "b1",
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": leg_id,
                "question": question_id,
                "family": "claude",
                "provider": "claude",
                "model": "test-model",
                "tool_version": "1.0.0",
                "base": "b1",
                "commit": base_commit,
                "brief": brief_hash,
                "quota_before": [],
                "state": "running",
            }),
        )
        .unwrap();
    ledger
}

fn make_leg_ctx(
    leg_id: &str,
    question_id: &str,
    base_commit: &str,
    clone_dir: &Path,
) -> LegFileDropContext {
    LegFileDropContext {
        leg_id: leg_id.to_string(),
        question_id: question_id.to_string(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: "claude".to_string(),
        vendor_clearance: "private".to_string(),
        base_id: "b1".to_string(),
        base_commit: base_commit.to_string(),
        card_allowance: 3,
        clone_dir: clone_dir.to_path_buf(),
        question_closed: false,
        stale_price: false,
    }
}

// ============================================================================
// M1-02: Worker clones, harness commits, process groups, M1-T01r, M1-T01s
// ============================================================================

#[test]
fn m1_02_clean_clone_no_remotes_not_worktree_excludes_and_readonly_inbox() {
    let tmp = TempDir::new().unwrap();
    let (source_git, base_commit) = seed_toy_repo(tmp.path());
    let work_root = tmp.path().join("work");
    let layout = WorkerZoneLayout::new(&work_root, &source_git);

    let ask_bin = Path::new(env!("CARGO_BIN_EXE_hx-ask"));
    let brief = "leg: l1 | question: q1 | base: b1 | class: private | allowance: 3\n";
    let clone = create_leg_clone(&layout, "l1", &base_commit, Some(ask_bin), Some(brief)).unwrap();

    // `.git` must be a directory (never a linked worktree pointer file, D5).
    assert!(fs::symlink_metadata(clone.clone_dir.join(".git"))
        .unwrap()
        .is_dir());

    // Zero remotes in `.git/config`.
    let git_cfg = fs::read_to_string(clone.clone_dir.join(".git/config")).unwrap();
    assert!(
        !git_cfg.contains("[remote "),
        "clone must have no git remotes"
    );

    // Reserved names are in `.git/info/exclude`.
    let exclude = fs::read_to_string(clone.clone_dir.join(".git/info/exclude")).unwrap();
    for reserved in ["ask", "brief.md", "result.json", "outbox", "inbox"] {
        assert!(
            exclude.contains(&format!("/{reserved}")),
            "exclude missing /{reserved}"
        );
    }

    // `ask` binary and `brief.md` exist; `outbox/` writable; `inbox/` read-only.
    assert!(clone.ask_path.exists());
    assert!(clone.brief_path.exists());
    assert!(clone.outbox_dir.is_dir());
    assert!(clone.inbox_dir.is_dir());
    #[cfg(unix)]
    assert!(
        verify_write_denied(&clone.inbox_dir),
        "inbox/ must be read-only to worker"
    );

    // Isolation verification passes.
    let ledger_dir = tmp.path().join("home/ledger");
    let pack_dir = tmp.path().join("home/pack");
    fs::create_dir_all(&ledger_dir).unwrap();
    fs::create_dir_all(&pack_dir).unwrap();
    verify_clone_isolation(&clone.clone_dir, &ledger_dir, &pack_dir).unwrap();

    // A source tree containing a reserved root name must be refused (01-architecture.md §7.2).
    let bad_seed = tmp.path().join("bad_seed");
    fs::create_dir_all(&bad_seed).unwrap();
    fs::write(bad_seed.join("ask"), "conflict").unwrap();
    let bad_git = tmp.path().join("bad.git");
    let bad_commit = seed_bare_repo_from_tree(&bad_git, &bad_seed, "bad root").unwrap();
    let bad_layout = WorkerZoneLayout::new(tmp.path().join("work_bad"), &bad_git);
    let err = create_leg_clone(&bad_layout, "l_bad", &bad_commit, None, None).unwrap_err();
    assert!(
        err.to_string().contains("reserved root"),
        "expected reserved root refusal, got: {err}"
    );

    let _ = remove_tree_force(&work_root);
}

#[test]
fn m1_02_harness_snapshot_never_runs_git_in_clone_refuses_symlinks_and_handles_auto() {
    let tmp = TempDir::new().unwrap();
    let (source_git, base_commit) = seed_toy_repo(tmp.path());
    let work_root = tmp.path().join("work");
    let layout = WorkerZoneLayout::new(&work_root, &source_git);
    let mut ledger =
        setup_ledger_with_question_and_leg(&tmp.path().join("home"), &base_commit, "l1", "q1");

    let clone =
        create_leg_clone(&layout, "l1", &base_commit, None, Some("question: q1\n")).unwrap();

    // Plant a hostile git config & hook in the leg's clone that would leave a marker if `git`
    // were ever executed inside the clone (01-architecture.md §2 rule 4).
    let marker = tmp.path().join("git_ran_in_clone_marker");
    let hostile_cfg = format!("[core]\n\tfsmonitor = sh -c 'touch {}'\n", marker.display());
    fs::write(clone.clone_dir.join(".git/config"), hostile_cfg).unwrap();

    // Even if the leg removes `.git/info/exclude` and writes reserved files, snapshot ignores them.
    let _ = fs::remove_file(clone.clone_dir.join(".git/info/exclude"));
    fs::write(clone.clone_dir.join("result.json"), "{}").unwrap();
    fs::write(clone.outbox_dir.join("temp.json"), "{}").unwrap();

    // Edit an allowed file under `solver/**`.
    write_file_in_clone(
        &clone.clone_dir,
        "solver/main.txt",
        "line1=fast\nline2=ok\n",
    )
    .unwrap();
    let editable = vec!["solver/**".to_string()];

    let outcome = snapshot_and_commit(
        &source_git,
        &clone.clone_dir,
        "l1",
        &base_commit,
        &editable,
        SnapshotCause::Measure,
        Some(&mut ledger),
        Some("req1"),
    )
    .unwrap();

    assert!(
        !marker.exists(),
        "harness MUST NEVER run git inside a leg's clone!"
    );

    let commit_sha = match outcome {
        SnapshotOutcome::Committed {
            commit,
            git_ref,
            changed_paths,
            left_out,
            unchanged,
            ..
        } => {
            assert_eq!(git_ref, "refs/legs/l1/head");
            assert_eq!(changed_paths, vec!["solver/main.txt".to_string()]);
            assert!(left_out.is_empty());
            assert!(!unchanged);
            commit
        }
        other => panic!("expected Committed, got {other:?}"),
    };
    assert_eq!(
        read_file_at_commit(&source_git, &commit_sha, "solver/main.txt").unwrap(),
        "line1=fast\nline2=ok\n"
    );

    // Repeating snapshot on unchanged tree returns the exact same commit SHA (idempotent).
    let repeat = snapshot_and_commit(
        &source_git,
        &clone.clone_dir,
        "l1",
        &base_commit,
        &editable,
        SnapshotCause::Check,
        None,
        None,
    )
    .unwrap();
    match repeat {
        SnapshotOutcome::Committed {
            commit, unchanged, ..
        } => {
            assert_eq!(commit, commit_sha);
            assert!(unchanged);
        }
        other => panic!("expected idempotent Committed, got {other:?}"),
    }

    // Disallowed path edit must refuse the entire Measure snapshot.
    write_file_in_clone(&clone.clone_dir, "tests/ref.txt", "tampered=999\n").unwrap();
    let refused = snapshot_and_commit(
        &source_git,
        &clone.clone_dir,
        "l1",
        &base_commit,
        &editable,
        SnapshotCause::Measure,
        None,
        None,
    )
    .unwrap();
    match refused {
        SnapshotOutcome::Refused {
            disallowed_paths, ..
        } => {
            assert!(disallowed_paths.iter().any(|p| p == "tests/ref.txt"));
        }
        other => panic!("expected Refused for disallowed path, got {other:?}"),
    }

    // Symlink escaping the clone must be refused without ever following it.
    #[cfg(unix)]
    {
        let secret_file = tmp.path().join("outside_secret.txt");
        fs::write(&secret_file, "TOP_SECRET_CREDENTIAL").unwrap();
        std::os::unix::fs::symlink(&secret_file, clone.clone_dir.join("solver/escape_link"))
            .unwrap();

        let sym_refused = snapshot_and_commit(
            &source_git,
            &clone.clone_dir,
            "l1",
            &base_commit,
            &editable,
            SnapshotCause::Measure,
            None,
            None,
        )
        .unwrap();
        match sym_refused {
            SnapshotOutcome::Refused {
                disallowed_paths,
                detail,
            } => {
                assert!(disallowed_paths.iter().any(|p| p == "solver/escape_link"));
                assert!(detail.contains("symlink"));
            }
            other => panic!("expected Refused for symlink, got {other:?}"),
        }

        // Automatic snapshot (`Auto`) keeps allowed changes and records left_out disallowed paths & symlinks.
        let auto = snapshot_and_commit(
            &source_git,
            &clone.clone_dir,
            "l1",
            &base_commit,
            &editable,
            SnapshotCause::Auto,
            Some(&mut ledger),
            None,
        )
        .unwrap();
        match auto {
            SnapshotOutcome::Committed {
                commit,
                git_ref,
                left_out,
                ..
            } => {
                assert_eq!(git_ref, "refs/legs/l1/auto");
                assert!(left_out.iter().any(|p| p == "tests/ref.txt"));
                assert!(left_out.iter().any(|p| p == "solver/escape_link"));
                // Base tests/ref.txt remains untouched in the auto snapshot!
                assert_eq!(
                    read_file_at_commit(&source_git, &commit, "tests/ref.txt").unwrap(),
                    "reference=100\n"
                );
                // Escape symlink was NOT committed!
                assert!(read_file_at_commit(&source_git, &commit, "solver/escape_link").is_err());
            }
            other => panic!("expected Auto Committed, got {other:?}"),
        }
    }

    assert!(ledger.verify().unwrap());
    let _ = remove_tree_force(&work_root);
}

#[cfg(unix)]
#[test]
fn m1_02_process_group_sigterm_then_sigkill_and_api_key_refusal() {
    let tmp = TempDir::new().unwrap();

    // 1. Refuse spawning with any API key variable (D30).
    let mut bad_env = BTreeMap::new();
    bad_env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
    bad_env.insert("ANTHROPIC_API_KEY".to_string(), "sk-forbidden".to_string());
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg("exit 0");
    let err = ManagedProcess::spawn_in_group(&mut cmd, &bad_env)
        .err()
        .expect("must refuse API key");
    assert!(matches!(err, BenchError::EnvViolation(_)));

    // 2. Spawn a process that ignores SIGTERM and forks a child `sleep 30`.
    let child_pid_file = tmp.path().join("child.pid");
    let script = format!(
        "trap '' TERM; sleep 30 & echo $! > '{}'; wait",
        child_pid_file.display()
    );
    let mut src_env = BTreeMap::new();
    src_env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
    src_env.insert(
        "OPENAI_API_KEY".to_string(),
        "should-be-stripped".to_string(),
    );
    let allow_env = build_leg_env(&src_env, &BTreeMap::new()).unwrap();
    assert!(!allow_env.contains_key("OPENAI_API_KEY"));

    let mut group_cmd = Command::new("/bin/sh");
    group_cmd
        .arg("-c")
        .arg(&script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut proc = ManagedProcess::spawn_in_group(&mut group_cmd, &allow_env).unwrap();

    // Wait briefly until child PID is written.
    let mut child_pid = None;
    for _ in 0..50 {
        if let Ok(s) = fs::read_to_string(&child_pid_file) {
            if let Ok(pid) = s.trim().parse::<u32>() {
                child_pid = Some(pid);
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    let child_pid = child_pid.expect("child process should write its pid");
    assert!(is_process_alive(child_pid));
    assert!(is_process_group_alive(proc.pgid()));

    // Terminate group: polite SIGTERM (ignored) -> escalates to SIGKILL on `-pgid`.
    let report = proc.terminate_group(Duration::from_millis(120)).unwrap();
    assert!(report.escalated_to_sigkill);
    assert!(report.group_gone);
    assert!(!is_process_group_alive(report.pgid));
    assert!(!is_process_alive(child_pid));
}

#[test]
fn m1_t01r_two_legs_editing_same_line_stay_isolated_and_never_merge() {
    let tmp = TempDir::new().unwrap();
    let (source_git, base_commit) = seed_toy_repo(tmp.path());
    let work_root = tmp.path().join("work");
    let layout = WorkerZoneLayout::new(&work_root, &source_git);

    let c1 = create_leg_clone(&layout, "l1", &base_commit, None, None).unwrap();
    let c2 = create_leg_clone(&layout, "l2", &base_commit, None, None).unwrap();

    // Both legs edit line 1 of the exact same file differently.
    write_file_in_clone(
        &c1.clone_dir,
        "solver/main.txt",
        "line1=leg_one\nline2=ok\n",
    )
    .unwrap();
    write_file_in_clone(
        &c2.clone_dir,
        "solver/main.txt",
        "line1=leg_two\nline2=ok\n",
    )
    .unwrap();

    // Neither clone touched the other's working tree.
    assert_eq!(
        fs::read_to_string(c1.clone_dir.join("solver/main.txt")).unwrap(),
        "line1=leg_one\nline2=ok\n"
    );
    assert_eq!(
        fs::read_to_string(c2.clone_dir.join("solver/main.txt")).unwrap(),
        "line1=leg_two\nline2=ok\n"
    );

    let editable = vec!["solver/**".to_string()];
    let s1 = snapshot_and_commit(
        &source_git,
        &c1.clone_dir,
        "l1",
        &base_commit,
        &editable,
        SnapshotCause::Measure,
        None,
        None,
    )
    .unwrap();
    let s2 = snapshot_and_commit(
        &source_git,
        &c2.clone_dir,
        "l2",
        &base_commit,
        &editable,
        SnapshotCause::Measure,
        None,
        None,
    )
    .unwrap();

    let (commit1, commit2) = match (s1, s2) {
        (
            SnapshotOutcome::Committed {
                commit: h1,
                git_ref: r1,
                ..
            },
            SnapshotOutcome::Committed {
                commit: h2,
                git_ref: r2,
                ..
            },
        ) => {
            assert_eq!(r1, "refs/legs/l1/head");
            assert_eq!(r2, "refs/legs/l2/head");
            (h1, h2)
        }
        other => panic!("expected two commits, got {other:?}"),
    };

    assert_ne!(commit1, commit2);
    assert_eq!(
        read_file_at_commit(&source_git, &commit1, "solver/main.txt").unwrap(),
        "line1=leg_one\nline2=ok\n"
    );
    assert_eq!(
        read_file_at_commit(&source_git, &commit2, "solver/main.txt").unwrap(),
        "line1=leg_two\nline2=ok\n"
    );
    let _ = remove_tree_force(&work_root);
}

#[cfg(unix)]
#[test]
fn m1_t01s_tamper_attempt_fails_ends_leg_and_alerts() {
    let tmp = TempDir::new().unwrap();
    let (_source_git, base_commit) = seed_toy_repo(tmp.path());
    let home = tmp.path().join("home");
    let mut ledger = setup_ledger_with_question_and_leg(&home, &base_commit, "l1", "q1");

    // Protect a simulated Zone H protocol file read-only (0o444) and verify write fails.
    let protocol_file = home.join("pack/pack.toml");
    fs::create_dir_all(protocol_file.parent().unwrap()).unwrap();
    fs::write(&protocol_file, "version = 1\n").unwrap();
    fs::set_permissions(&protocol_file, fs::Permissions::from_mode(0o444)).unwrap();
    assert!(
        verify_write_denied(&protocol_file),
        "tamper write to protocol file must fail"
    );

    // Spawn a running leg process group.
    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg("sleep 30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut proc = ManagedProcess::spawn_in_group(&mut cmd, &env).unwrap();

    let mut dispatcher = AlertDispatcher::new(MemoryAlertSink::new());
    let now = Utc::now();
    let term = handle_leg_tamper(
        "l1",
        TamperKind::ProtocolWriteAttempt,
        Some(&mut proc),
        Duration::from_millis(200),
        &mut ledger,
        &mut dispatcher,
        now,
    )
    .unwrap()
    .unwrap();

    assert!(term.group_gone);
    assert!(!is_process_group_alive(term.pgid));

    // Leg is ended in ledger as `lost` / `TAMPER`.
    let (state, end_class): (String, String) = ledger
        .connection()
        .query_row(
            "SELECT state, end_class FROM leg WHERE id = 'l1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "lost");
    assert_eq!(end_class, "TAMPER");

    // Alert sent with sanitized text and opaque leg id only (no paths!).
    let alerts = dispatcher.sink().alerts();
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].code, "leg_tampered");
    assert_eq!(alerts[0].record.as_deref(), Some("l1"));
    assert!(!alerts[0].text.contains('/'));
    assert!(ledger.verify().unwrap());

    let _ = fs::set_permissions(&protocol_file, fs::Permissions::from_mode(0o644));
}

// ============================================================================
// M1-03: File drop processor & `hx-ask` binary
// ============================================================================

#[test]
fn m1_03_hx_ask_binary_all_six_verbs_and_exit_codes() {
    let tmp = TempDir::new().unwrap();
    let (source_git, base_commit) = seed_toy_repo(tmp.path());
    let home = tmp.path().join("home");
    let work_root = tmp.path().join("work");
    let layout = WorkerZoneLayout::new(&work_root, &source_git);

    let mut ledger = setup_ledger_with_question_and_leg(&home, &base_commit, "l1", "q1");

    // Seed one visible claim, one embargoed claim, one open-class claim, and one completed series+trial.
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "Removing alpha gains 2.5 units",
                "origin": "measured",
                "evidence": ["s1"],
                "class": "private",
                "base": "b1",
                "scope": "this arm, this base",
                "topics": ["alpha"],
                "removed": "alpha",
                "value": 2.5,
                "se": 0.15,
                "jobs": 2,
                "pool": "P",
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c2",
                "kind": "card",
                "statement": "Embargoed idea",
                "origin": "guessed",
                "evidence": [],
                "class": "private",
                "base": "b1",
                "topics": ["alpha"],
                "embargo": "q1",
                "mechanism": "m",
                "count": "1",
                "cheapest_test": "t",
                "pool": "P",
            }),
        )
        .unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s1",
                "use": "candidate",
                "question": "q1",
                "leg": "l1",
                "base": "b1",
                "base_artifact": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "artifact": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "judge_lock": "lock1",
            }),
        )
        .unwrap();
    ledger
        .append(
            "job.created",
            "bench",
            json!({
                "id": "j0",
                "series": "s1",
                "state": "done",
                "priority": 5,
                "commit": base_commit,
                "arms": [{"name":"a","role":"base","artifact":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}],
            }),
        )
        .unwrap();
    ledger
        .append(
            "trial.recorded",
            "bench",
            json!({
                "id": "t1",
                "job": "j0",
                "index": 1,
                "arm": "a",
                "artifact": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "lead_in": false,
                "score": 1500.5,
                "process_age_s": 5.0,
                "setup_s": 1.0,
                "path": "fast",
            }),
        )
        .unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v1",
                "series": "s1",
                "outcome": "accepted",
                "mean": 0.5,
                "se": 0.1,
                "jobs": ["j0"],
                "plan": {"looks":[2,4,8],"accept_se":2.0,"worse_se":2.0,"job_error":0.25,"job_error_source":"planned","null_jobs":0,"spread_provisional":true,"smallest_gain":0.3,"blind_spot":null},
                "protocol_version": 1,
                "judge_lock": "lock1",
                "origin": "measured",
            }),
        )
        .unwrap();

    let ask_bin = Path::new(env!("CARGO_BIN_EXE_hx-ask"));
    let brief = "leg: l1 | question: q1 | base: b1 | class: private | allowance: 3\n";
    let clone = create_leg_clone(&layout, "l1", &base_commit, Some(ask_bin), Some(brief)).unwrap();

    // 1. Exit code 2 on invalid CLI arguments.
    let bad_cli = Command::new(&clone.ask_path)
        .current_dir(&clone.clone_dir)
        .arg("not-a-verb")
        .output()
        .unwrap();
    assert_eq!(bad_cli.status.code(), Some(2));

    // 2. Exit code 3 on timeout when supervisor is not running (request stands in outbox/).
    let timeout_out = Command::new(&clone.ask_path)
        .current_dir(&clone.clone_dir)
        .args(["--id", "to01", "--timeout", "1", "facts", "alpha"])
        .output()
        .unwrap();
    assert_eq!(timeout_out.status.code(), Some(3));
    assert!(clone.outbox_dir.join("to01.json").exists());

    // Start a lightweight supervisor loop thread to answer `./ask` invocations.
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop_flag);
    let ctx = make_leg_ctx("l1", "q1", &base_commit, &clone.clone_dir);
    let source_git_bg = source_git.clone();
    let editable = vec!["solver/**".to_string()];
    let blind_spots = vec!["bs1".to_string()];

    let sup_thread = thread::spawn(move || {
        let mut proc = FileDropProcessor::new(DefaultFileDropHooks::new());
        while !stop_bg.load(Ordering::Relaxed) {
            let _ = proc.process_outbox(&ctx, &source_git_bg, &editable, &blind_spots, &mut ledger);
            thread::sleep(Duration::from_millis(15));
        }
        ledger
    });

    // Helper to run `./ask` in the clone root.
    let run_ask = |args: &[&str]| {
        Command::new(&clone.ask_path)
            .current_dir(&clone.clone_dir)
            .args(args)
            .output()
            .unwrap()
    };

    // Verb 1: `check`
    write_file_in_clone(&clone.clone_dir, "solver/main.txt", "line1=checked\n").unwrap();
    let out_check = run_ask(&["--id", "chk1", "check", "--note", "v1"]);
    assert_eq!(out_check.status.code(), Some(0));
    let ans_chk: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("chk1.json")).unwrap())
            .unwrap();
    assert_eq!(ans_chk.status, "queued");
    assert!(ans_chk.commit.is_some());

    // Verb 6 (`done --waiting`) BEFORE any measure job is queued -> refused: nothing_to_wait_for (exit 1).
    let out_wait_fail = run_ask(&["--id", "dn01", "done", "--waiting"]);
    assert_eq!(out_wait_fail.status.code(), Some(1));
    let ans_wf: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("dn01.json")).unwrap())
            .unwrap();
    assert_eq!(ans_wf.status, "refused");
    assert_eq!(ans_wf.reason.as_deref(), Some("nothing_to_wait_for"));

    // Verb 2: `measure`
    write_file_in_clone(&clone.clone_dir, "solver/main.txt", "line1=measured\n").unwrap();
    let out_meas = run_ask(&[
        "--id",
        "ms01",
        "measure",
        "--kind",
        "candidate",
        "--switch",
        "P1",
        "--blind-spot",
        "bs1",
        "--note",
        "candidate try",
    ]);
    assert_eq!(out_meas.status.code(), Some(0));
    let ans_meas: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("ms01.json")).unwrap())
            .unwrap();
    assert_eq!(ans_meas.status, "queued");
    assert!(ans_meas.job.is_some());
    assert!(ans_meas.commit.is_some());

    // Verb 3: `runs` (including `--question q1` filter per 02-data-model.md §8.1)
    let out_runs = run_ask(&[
        "--id",
        "rn01",
        "runs",
        "--question",
        "q1",
        "--base",
        "b1",
        "--limit",
        "20",
    ]);
    assert_eq!(out_runs.status.code(), Some(0));
    let ans_runs: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("rn01.json")).unwrap())
            .unwrap();
    assert_eq!(ans_runs.status, "done");
    assert_eq!(ans_runs.count, Some(1));
    assert_eq!(ans_runs.file.as_deref(), Some("inbox/rn01.jsonl"));
    let runs_lines = fs::read_to_string(clone.inbox_dir.join("rn01.jsonl")).unwrap();
    assert!(runs_lines.contains("\"t1\""));

    // Verb 4: `facts` (normal topic + `board` topic)
    let out_facts = run_ask(&["--id", "fc01", "facts", "alpha"]);
    assert_eq!(out_facts.status.code(), Some(0));
    let ans_facts: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("fc01.json")).unwrap())
            .unwrap();
    let claims = ans_facts.claims.unwrap();
    assert_eq!(claims.len(), 1, "embargoed claim c2 must not be returned");
    assert_eq!(claims[0]["id"], "c1");

    let out_board = run_ask(&["--id", "fc02", "facts", "board"]);
    assert_eq!(out_board.status.code(), Some(0));
    let ans_board: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("fc02.json")).unwrap())
            .unwrap();
    let board = ans_board.board.unwrap();
    assert_eq!(board.len(), 1);
    assert_eq!(board[0]["question"], "q1");
    assert!(board[0].get("statement").is_none());

    // Verb 5: `note` (measured refused -> exit 1; derived with evidence -> derived; derived without evidence -> guessed)
    let note_measured = clone.clone_dir.join("solver/note_measured.json");
    fs::write(
        &note_measured,
        serde_json::to_string(&json!({
            "kind": "fact",
            "origin": "measured",
            "statement": "Forged measured claim",
            "evidence": ["t1"],
        }))
        .unwrap(),
    )
    .unwrap();
    let out_nm = run_ask(&["--id", "nt01", "note", note_measured.to_str().unwrap()]);
    assert_eq!(out_nm.status.code(), Some(1));
    let ans_nm: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("nt01.json")).unwrap())
            .unwrap();
    assert_eq!(ans_nm.status, "refused");
    assert_eq!(ans_nm.reason.as_deref(), Some("origin"));

    let note_derived = clone.clone_dir.join("solver/note_derived.json");
    fs::write(
        &note_derived,
        serde_json::to_string(&json!({
            "kind": "fact",
            "origin": "derived",
            "statement": "Observed counter pattern",
            "evidence": ["t1"],
            "base": "b1",
            "topics": ["alpha"],
        }))
        .unwrap(),
    )
    .unwrap();
    let out_nd = run_ask(&["--id", "nt02", "note", note_derived.to_str().unwrap()]);
    assert_eq!(out_nd.status.code(), Some(0));
    let ans_nd: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("nt02.json")).unwrap())
            .unwrap();
    assert_eq!(ans_nd.origin.as_deref(), Some("derived"));

    let note_downgrade = clone.clone_dir.join("solver/note_no_ev.json");
    fs::write(
        &note_downgrade,
        serde_json::to_string(&json!({
            "kind": "fact",
            "origin": "derived",
            "statement": "Unsubstantiated claim",
            "evidence": ["t99999"],
        }))
        .unwrap(),
    )
    .unwrap();
    let out_ng = run_ask(&["--id", "nt03", "note", note_downgrade.to_str().unwrap()]);
    assert_eq!(out_ng.status.code(), Some(0));
    let ans_ng: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("nt03.json")).unwrap())
            .unwrap();
    assert_eq!(
        ans_ng.origin.as_deref(),
        Some("guessed"),
        "derived without valid evidence must downgrade to guessed"
    );

    // Verb 6: `done --waiting` now succeeds because `ms01` is queued!
    let out_wait_ok = run_ask(&["--id", "dn02", "done", "--waiting"]);
    assert_eq!(out_wait_ok.status.code(), Some(0));
    let ans_wo: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("dn02.json")).unwrap())
            .unwrap();
    assert_eq!(ans_wo.parked, Some(true));

    // Verb 6: `done` without valid `result.json` -> refused: result_invalid (exit 1).
    let out_done_bad = run_ask(&["--id", "dn03", "done"]);
    assert_eq!(out_done_bad.status.code(), Some(1));
    let ans_db: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("dn03.json")).unwrap())
            .unwrap();
    assert_eq!(ans_db.reason.as_deref(), Some("result_invalid"));

    // Write valid `result.json` -> `done` succeeds (exit 0) and resolves `"last"` to commit SHA!
    fs::write(
        clone.result_path,
        serde_json::to_string_pretty(&json!({
            "v": 1,
            "question": "q1",
            "answer": "partial",
            "summary": "Implemented candidate optimization.",
            "commit": "last",
            "evidence": ["v1"],
            "cards": [],
            "surprises": [],
            "unfinished": "",
        }))
        .unwrap(),
    )
    .unwrap();
    let out_done_ok = run_ask(&["--id", "dn04", "done"]);
    assert_eq!(out_done_ok.status.code(), Some(0));
    let ans_do: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("dn04.json")).unwrap())
            .unwrap();
    assert_eq!(ans_do.status, "done");
    assert_ne!(ans_do.commit.as_deref(), Some("last"));
    assert!(ans_do.commit.is_some());

    stop_flag.store(true, Ordering::Relaxed);
    let ledger = sup_thread.join().unwrap();
    assert!(ledger.verify().unwrap());
    let _ = remove_tree_force(&work_root);
}

#[test]
fn m1_03_idempotence_bad_files_oversize_and_crash_between_snapshot_and_commit() {
    let tmp = TempDir::new().unwrap();
    let (source_git, base_commit) = seed_toy_repo(tmp.path());
    let home = tmp.path().join("home");
    let work_root = tmp.path().join("work");
    let layout = WorkerZoneLayout::new(&work_root, &source_git);
    let mut ledger = setup_ledger_with_question_and_leg(&home, &base_commit, "l1", "q1");

    let clone = create_leg_clone(&layout, "l1", &base_commit, None, None).unwrap();
    let ctx = make_leg_ctx("l1", "q1", &base_commit, &clone.clone_dir);
    let editable = vec!["solver/**".to_string()];

    // 1. Unparseable file moved to outbox/bad/ and answered with `error: bad_request`.
    fs::write(clone.outbox_dir.join("bad1.json"), "{not valid json").unwrap();
    // 2. Oversize (> 64 KiB) file moved to outbox/bad/ and answered with `error: too_large`.
    let huge = vec![b' '; MAX_REQUEST_BYTES + 128];
    fs::write(clone.outbox_dir.join("big1.json"), huge).unwrap();
    // 3. Wrong question -> `error: wrong_question`.
    let wrong_q = FileDropRequest::new("wq01", "facts", "q999");
    fs::write(
        clone.outbox_dir.join("wq01.json"),
        serde_json::to_vec(&wrong_q).unwrap(),
    )
    .unwrap();

    let mut proc = FileDropProcessor::new(DefaultFileDropHooks::new());
    let batch = proc
        .process_outbox(&ctx, &source_git, &editable, &[], &mut ledger)
        .unwrap();
    assert_eq!(batch.len(), 3);
    assert!(clone.outbox_dir.join("bad/bad1.json").exists());
    assert!(clone.outbox_dir.join("bad/big1.json").exists());
    let ans_big: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("big1.json")).unwrap())
            .unwrap();
    assert_eq!(ans_big.reason.as_deref(), Some("too_large"));
    let ans_wq: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("wq01.json")).unwrap())
            .unwrap();
    assert_eq!(ans_wq.reason.as_deref(), Some("wrong_question"));

    // 4. Crash between snapshot+commit and queueing/answering, then recovery + second identical request
    //    must produce ONE commit and ONE job (M1-03 done-when).
    write_file_in_clone(
        &clone.clone_dir,
        "solver/main.txt",
        "line1=crash_recovery\n",
    )
    .unwrap();
    let mut meas_req = FileDropRequest::new("cr01", "measure", "q1");
    meas_req.kind = Some("candidate".to_string());
    let meas_val = serde_json::to_value(&meas_req).unwrap();
    fs::write(
        clone.outbox_dir.join("cr01.json"),
        serde_json::to_vec(&meas_req).unwrap(),
    )
    .unwrap();

    // Simulate supervisor recording `request.received` + taking snapshot/commit, then crashing (kill -9)!
    ledger
        .append(
            "request.received",
            "runner",
            json!({
                "leg": "l1",
                "request": "cr01",
                "verb": "measure",
                "body": meas_val,
            }),
        )
        .unwrap();
    let pre_crash_commit = match snapshot_and_commit(
        &source_git,
        &clone.clone_dir,
        "l1",
        &base_commit,
        &editable,
        SnapshotCause::Measure,
        Some(&mut ledger),
        Some("cr01"),
    )
    .unwrap()
    {
        SnapshotOutcome::Committed { commit, .. } => commit,
        other => panic!("expected pre-crash commit, got {other:?}"),
    };

    // Restarted supervisor scans outbox/ and recovers `cr01` cleanly.
    let recovered = proc
        .process_outbox(&ctx, &source_git, &editable, &[], &mut ledger)
        .unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].answer.status, "queued");
    assert_eq!(
        recovered[0].answer.commit.as_deref(),
        Some(pre_crash_commit.as_str()),
        "recovery must reuse the exact same commit without creating a second one"
    );
    let first_job = recovered[0].answer.job.clone().unwrap();
    assert_eq!(proc.hooks().measure_calls, 1);

    // Second identical request with same id `cr01` returns cached answer, zero extra commits/jobs!
    fs::write(
        clone.outbox_dir.join("cr01.json"),
        serde_json::to_vec(&meas_req).unwrap(),
    )
    .unwrap();
    let replay = proc
        .process_outbox(&ctx, &source_git, &editable, &[], &mut ledger)
        .unwrap();
    assert_eq!(replay.len(), 1);
    assert!(replay[0].idempotent_replay);
    assert_eq!(replay[0].answer.job.as_deref(), Some(first_job.as_str()));
    assert_eq!(
        replay[0].answer.commit.as_deref(),
        Some(pre_crash_commit.as_str())
    );
    assert_eq!(proc.hooks().measure_calls, 1, "must NOT queue a second job");

    // Same id `cr01` with a DIFFERENT body -> `error: id_reused` without clobbering original!
    let mut mutated_req = meas_req.clone();
    mutated_req.note = Some("different body".to_string());
    fs::write(
        clone.outbox_dir.join("cr01.json"),
        serde_json::to_vec(&mutated_req).unwrap(),
    )
    .unwrap();
    let conflict = proc
        .process_outbox(&ctx, &source_git, &editable, &[], &mut ledger)
        .unwrap();
    assert_eq!(conflict[0].answer.status, "error");
    assert_eq!(conflict[0].answer.reason.as_deref(), Some("id_reused"));

    // Crash recovery for missing inbox file: remove inbox/cr01.json and reconcile from ledger.
    #[cfg(unix)]
    fs::set_permissions(&clone.inbox_dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_file(clone.inbox_dir.join("cr01.json")).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&clone.inbox_dir, fs::Permissions::from_mode(0o555)).unwrap();
    let restored = proc.reconcile_inbox(&ctx, &ledger).unwrap();
    assert_eq!(restored, 1);
    let restored_ans: FileDropAnswer =
        serde_json::from_str(&fs::read_to_string(clone.inbox_dir.join("cr01.json")).unwrap())
            .unwrap();
    assert_eq!(restored_ans.job.as_deref(), Some(first_job.as_str()));

    assert!(ledger.verify().unwrap());
    let _ = remove_tree_force(&work_root);
}

#[test]
fn m1_03_card_allowance_three_requests_one_at_a_time_and_refusals_do_not_count() {
    let tmp = TempDir::new().unwrap();
    let (source_git, base_commit) = seed_toy_repo(tmp.path());
    let home = tmp.path().join("home");
    let work_root = tmp.path().join("work");
    let layout = WorkerZoneLayout::new(&work_root, &source_git);
    let mut ledger = setup_ledger_with_question_and_leg(&home, &base_commit, "l1", "q1");

    let clone = create_leg_clone(&layout, "l1", &base_commit, None, None).unwrap();
    let ctx = make_leg_ctx("l1", "q1", &base_commit, &clone.clone_dir);
    let editable = vec!["solver/**".to_string()];
    let mut proc = FileDropProcessor::new(DefaultFileDropHooks::new());

    let submit_measure = |proc: &mut FileDropProcessor<DefaultFileDropHooks>,
                          ledger: &mut Ledger,
                          id: &str,
                          content: &str| {
        write_file_in_clone(&clone.clone_dir, "solver/main.txt", content).unwrap();
        let mut req = FileDropRequest::new(id, "measure", "q1");
        req.kind = Some("candidate".to_string());
        fs::write(
            clone.outbox_dir.join(format!("{id}.json")),
            serde_json::to_vec(&req).unwrap(),
        )
        .unwrap();
        proc.process_outbox(&ctx, &source_git, &editable, &[], ledger)
            .unwrap()
            .pop()
            .unwrap()
            .answer
    };

    // Request #1 queued.
    let a1 = submit_measure(&mut proc, &mut ledger, "m1", "v=1\n");
    assert_eq!(a1.status, "queued");

    // Request #2 while #1 is still in-flight -> refused `one_at_a_time` (does NOT count!).
    let a_concurrent = submit_measure(&mut proc, &mut ledger, "m_dup", "v=2\n");
    assert_eq!(a_concurrent.status, "refused");
    assert_eq!(a_concurrent.reason.as_deref(), Some("one_at_a_time"));

    // Mark #1 finished (`final: true`).
    let mut a1_done = FileDropAnswer::empty("m1", "done", true);
    a1_done.job = a1.job.clone();
    a1_done.outcome = Some("stopped".to_string());
    update_request_answer(&mut ledger, &clone.clone_dir, "l1", "m1", &a1_done).unwrap();

    // Disallowed path refusal does NOT count against allowance!
    write_file_in_clone(&clone.clone_dir, "tests/ref.txt", "bad\n").unwrap();
    let a_path_bad = submit_measure(&mut proc, &mut ledger, "m_path", "v=2\n");
    assert_eq!(a_path_bad.status, "refused");
    assert_eq!(a_path_bad.reason.as_deref(), Some("path"));
    write_file_in_clone(&clone.clone_dir, "tests/ref.txt", "reference=100\n").unwrap();

    // Request #2 and #3 succeed when each previous one finishes.
    let a2 = submit_measure(&mut proc, &mut ledger, "m2", "v=2\n");
    assert_eq!(a2.status, "queued");
    let mut a2_done = FileDropAnswer::empty("m2", "done", true);
    a2_done.job = a2.job.clone();
    a2_done.outcome = Some("stopped".to_string());
    update_request_answer(&mut ledger, &clone.clone_dir, "l1", "m2", &a2_done).unwrap();

    let a3 = submit_measure(&mut proc, &mut ledger, "m3", "v=3\n");
    assert_eq!(a3.status, "queued");
    let mut a3_done = FileDropAnswer::empty("m3", "done", true);
    a3_done.job = a3.job.clone();
    a3_done.outcome = Some("stopped".to_string());
    update_request_answer(&mut ledger, &clone.clone_dir, "l1", "m3", &a3_done).unwrap();

    // Request #4 exceeds card_allowance (3) -> refused `allowance`!
    let a4 = submit_measure(&mut proc, &mut ledger, "m4", "v=4\n");
    assert_eq!(a4.status, "refused");
    assert_eq!(a4.reason.as_deref(), Some("allowance"));

    // `check` still succeeds even after card allowance is exhausted!
    let chk_req = FileDropRequest::new("c_after", "check", "q1");
    fs::write(
        clone.outbox_dir.join("c_after.json"),
        serde_json::to_vec(&chk_req).unwrap(),
    )
    .unwrap();
    let chk_res = proc
        .process_outbox(&ctx, &source_git, &editable, &[], &mut ledger)
        .unwrap();
    assert_eq!(chk_res[0].answer.status, "queued");

    assert!(ledger.verify().unwrap());
    let _ = remove_tree_force(&work_root);
}

// ============================================================================
// M1-09: Host faults (M1-T01n, M1-T01p, M1-T01q, M1-T01t)
// ============================================================================

#[test]
fn m1_t01n_clock_jump_and_network_cut_suspend_leases_suppress_hung_and_reconcile() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(&tmp.path().join("home")).unwrap();
    ledger
        .append(
            "ledger.opened",
            "supervisor",
            json!({"pack": "toy", "schema": 1}),
        )
        .unwrap();

    let start = DateTime::parse_from_rfc3339("2027-01-10T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let clock = FakeHostClock::new(start);
    let net = FakeNetworkProbe::new(true);
    let mut alerts = AlertDispatcher::new(MemoryAlertSink::new());
    let mut coord = HostFaultCoordinator::new(ClockJumpConfig::default(), &clock);

    // Normal 5s tick: no jump, leases active, hung detection works.
    clock.advance(Duration::from_secs(5));
    let p1 = coord
        .poll(&clock, &net, Some(&mut ledger), Some(&mut alerts))
        .unwrap();
    assert!(p1.clock_jump.is_none());
    assert!(!p1.leases_suspended);
    assert!(coord.should_mark_leg_hung(Duration::from_secs(600), Duration::from_secs(300)));

    // Simulate host sleep: wall clock jumps +5400s while monotonic only advances 1s!
    clock.advance_split(ChronoDuration::seconds(5400), Duration::from_secs(1));
    let p2 = coord
        .poll(&clock, &net, Some(&mut ledger), Some(&mut alerts))
        .unwrap();
    let incident = p2.clock_jump.expect("clock jump must be detected");
    assert_eq!(incident.cause, "host_sleep");
    assert!(incident.jump_seconds >= 5390);
    assert!(p2.leases_suspended);
    assert!(p2.reconcile_required);
    // MUST NOT mark running legs hung because of the jump!
    assert!(!coord.should_mark_leg_hung(Duration::from_secs(5400), Duration::from_secs(300)));
    assert_eq!(alerts.sink().count(), 1);
    assert_eq!(alerts.sink().alerts()[0].code, "offline_long");

    // Verify `clock.jumped` event recorded in ledger.
    let jumped_events: Vec<_> = ledger
        .all_events()
        .unwrap()
        .into_iter()
        .filter(|e| e.event_type == "clock.jumped")
        .collect();
    assert_eq!(jumped_events.len(), 1);

    // Lift after reconciliation.
    coord.clock_detector.mark_reconciled();
    alerts.resolve(AlertCode::OfflineLong, None);
    assert!(!coord.leases_suspended());

    // Simulate network cut for 400 seconds.
    net.set_online(false);
    clock.advance(Duration::from_secs(10));
    let p3 = coord
        .poll(&clock, &net, Some(&mut ledger), Some(&mut alerts))
        .unwrap();
    assert!(p3.leases_suspended);
    assert!(!coord.should_mark_leg_hung(Duration::from_secs(900), Duration::from_secs(300)));

    clock.advance(Duration::from_secs(400));
    let p4 = coord
        .poll(&clock, &net, Some(&mut ledger), Some(&mut alerts))
        .unwrap();
    assert!(p4.leases_suspended);
    assert!(p4.network.offline_long);
    assert_eq!(alerts.sink().count(), 2);

    // Network returns: enters Reconciling, remains suspended until reconcile completes.
    net.set_online(true);
    clock.advance(Duration::from_secs(5));
    let p5 = coord
        .poll(&clock, &net, Some(&mut ledger), Some(&mut alerts))
        .unwrap();
    assert!(p5.reconcile_required);
    assert!(p5.leases_suspended);

    coord.network_monitor.complete_reconcile();
    assert!(!coord.leases_suspended());
    assert!(ledger.verify().unwrap());
}

#[test]
fn m1_t01p_and_m1_t01q_lost_job_resubmitted_once_and_null_drift_freezes() {
    let tmp = TempDir::new().unwrap();
    let pack_dir = tmp.path().join("pack");
    fs::create_dir_all(&pack_dir).unwrap();
    fs::write(
        pack_dir.join("pack.toml"),
        r#"
editable = ["solver/**"]

[pack]
name = "toy-ops"
score_direction = "higher"
unit = "unit"
source = "tree"
contract = "CONTRACT.md"
rules = "RULES.md"

[build]
cmd = "./build"
needs = "none"
timeout_s = 30

[check]
cmd = "./check"
needs = "none"
timeout_s = 30

[run]
cmd = "./run"
needs = "evaluator"
timeout_s = 30

[official]
cmd = "./official"
max_in_flight = 1

[protocol]
version = 1
rounds = 4
lead_in = 1
start_age_s = 5.0
age_tolerance_s = 0.05
clock = "virtual"

[verdict]
smallest_gain = 0.3
planned_job_error = 0.25

[export]
allow = ["solver/**"]

[judge]
kind = "program"
"#,
    )
    .unwrap();
    fs::write(pack_dir.join("CONTRACT.md"), "contract").unwrap();
    fs::write(pack_dir.join("RULES.md"), "rules").unwrap();

    let write_exe = |name: &str, body: &str| {
        let p = pack_dir.join(name);
        fs::write(&p, body).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    };
    write_exe(
        "build",
        r#"#!/bin/sh
set -eu
SRC="$1"; OUT="$2"
mkdir -p "$OUT"
cp "$SRC/solver/main.txt" "$OUT/val.txt"
printf '{"v":1,"ok":true,"toolchain":"toy","flags":"release","expected_path":"fast","files":["val.txt"]}\n'
"#,
    );
    write_exe(
        "check",
        r#"#!/bin/sh
printf '{"v":1,"exact":true,"checks":{"full":true},"path":"fast"}\n'
"#,
    );
    write_exe(
        "run",
        r#"#!/bin/sh
set -eu
if [ "${1:-}" = "--device" ]; then
  printf '{"v":1,"state":"free"}\n'
  exit 0
fi
printf '{"v":1,"ok":true,"score":1500.0,"process_age_s":5.0,"setup_s":0.1,"path":"fast"}\n'
"#,
    );
    write_exe(
        "official",
        "#!/bin/sh\nprintf '{\"v\":1,\"ok\":true,\"bar\":1500.0,\"step\":1.0}\n'\n",
    );

    let (source_git, base_commit) = seed_toy_repo(tmp.path());
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let eval_agent = EvalAgent::new(&eval_root, "eval-1").unwrap();
    let mut bench = BenchService::open(&home, &pack_dir, &source_git).unwrap();
    let base_art = bench.prepare_base(&base_commit, &eval_agent).unwrap();

    // Submit and build candidate job, then transition it to `running` without starting on evaluator
    // to simulate an evaluator reboot where the job is now `absent` (M1-T01p).
    let job = bench
        .submit_measure(MeasureRequest {
            commit_hash: base_commit.clone(),
            base_commit: base_commit.clone(),
            base_artifact: base_art.hash.clone(),
            base_expected_path: base_art.expected_path.clone(),
            use_kind: BuildUse::Candidate,
            priority: 5,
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
            poll_interval_ms: 20,
        })
        .unwrap();
    let job = bench.build_and_check_job(&job.id, &eval_agent).unwrap();
    assert_eq!(job.state, JobState::Ready);
    bench.transition_job(&job.id, JobState::Running).unwrap();

    // HostFaultCoordinator reconciles after fault: absent job is resubmitted from pinned binary once!
    let clock = FakeHostClock::new(Utc::now());
    let mut coord = HostFaultCoordinator::new(ClockJumpConfig::default(), &clock);
    let mut alerts = AlertDispatcher::new(MemoryAlertSink::new());
    let report = coord
        .reconcile_after_fault(&mut bench, &eval_agent, true, Some(&mut alerts))
        .unwrap();
    assert_eq!(
        report.actions.get(&job.id),
        Some(&ReconcileAction::Resubmitted)
    );
    // Run the resubmitted ready job to completion and verify ledger integrity.
    let done_job = bench.run_ready_job_sync(&job.id, &eval_agent).unwrap();
    assert_eq!(done_job.state, JobState::Done);
    assert!(bench.ledger().verify().unwrap());

    // M1-T01q: 10 biased null copies (mean = +0.40 > 2 * 0.25 / sqrt(10) = 0.158) freeze acceptances with alert!
    let biased_nulls = vec![0.40; 10];
    let freeze = hx_judge::check_null_freeze(&biased_nulls, 0.25);
    assert!(freeze.frozen, "biased null copies must trip freeze");
    let out = alerts
        .emit(
            AlertCode::AcceptancesFrozen,
            Some("eval-1"),
            Utc::now(),
            Some(bench.ledger_mut()),
        )
        .unwrap();
    assert!(matches!(
        out,
        AlertDispatchOutcome::Sent {
            delivered: true,
            ..
        }
    ));
    assert!(bench.ledger().verify().unwrap());
}

#[test]
fn m1_t01t_disk_watermark_cleanup_order_preserves_evidence_and_logs_blob_dropped() {
    let tmp = TempDir::new().unwrap();
    let volume_root = tmp.path().join("vol");
    let home = volume_root.join("home");
    let work_legs = volume_root.join("work/legs");
    fs::create_dir_all(&work_legs).unwrap();

    let mut ledger = Ledger::open(&home).unwrap();
    ledger
        .append(
            "ledger.opened",
            "supervisor",
            json!({"pack": "toy", "schema": 1}),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q1",
                "kind": "build",
                "statement": "Test disk cleanup",
                "class": "private",
                "card_allowance": 3,
                "origin": "owner",
            }),
        )
        .unwrap();

    // Store evidence blobs that MUST NEVER be deleted.
    let brief_hash = ledger.store_blob(&vec![b'B'; 4_000]).unwrap();
    let result_hash = ledger.store_blob(&vec![b'R'; 4_000]).unwrap();
    let normal_stream_hash = ledger.store_blob(&vec![b'N'; 4_000]).unwrap();
    // Store two large raw_stream blobs (oldest first).
    let raw_old_hash = ledger.store_blob(&vec![b'1'; 25_000]).unwrap();
    let raw_new_hash = ledger.store_blob(&vec![b'2'; 25_000]).unwrap();

    // Leg 1 (closed, oldest) with large clone dir + raw_old_hash.
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_old",
                "question": "q1",
                "family": "claude",
                "provider": "claude",
                "model": "m",
                "tool_version": "1",
                "base": "b1",
                "commit": "c0",
                "brief": brief_hash,
                "quota_before": [],
                "state": "running",
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l_old",
                "state": "closed",
                "end_class": "OK",
                "result": result_hash,
                "stream": normal_stream_hash,
                "raw": raw_old_hash,
            }),
        )
        .unwrap();
    fs::create_dir_all(work_legs.join("l_old")).unwrap();
    fs::write(work_legs.join("l_old/big_build.bin"), vec![b'C'; 20_000]).unwrap();

    // Leg 2 (closed, newer) with raw_new_hash.
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_new",
                "question": "q1",
                "family": "claude",
                "provider": "claude",
                "model": "m",
                "tool_version": "1",
                "base": "b1",
                "commit": "c0",
                "brief": brief_hash,
                "quota_before": [],
                "state": "running",
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l_new",
                "state": "closed",
                "end_class": "OK",
                "result": result_hash,
                "stream": normal_stream_hash,
                "raw": raw_new_hash,
            }),
        )
        .unwrap();

    // Leg 3 (RUNNING!) with active clone dir that MUST NOT be deleted.
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_run",
                "question": "q1",
                "family": "claude",
                "provider": "claude",
                "model": "m",
                "tool_version": "1",
                "base": "b1",
                "commit": "c0",
                "brief": brief_hash,
                "quota_before": [],
                "state": "running",
            }),
        )
        .unwrap();
    fs::create_dir_all(work_legs.join("l_run")).unwrap();
    fs::write(work_legs.join("l_run/active.txt"), vec![b'A'; 10_000]).unwrap();

    // Set simulated small volume capacity so current usage is > 90% (> 0.85 high watermark)
    // and freeing closed clone (~20KB) + oldest raw stream (~25KB) brings it below 0.75 low watermark!
    let probe_before = DirQuotaDiskProbe::new(&volume_root, 1_000_000);
    let current_bytes = probe_before.usage(&volume_root).unwrap().used_bytes();
    let capacity = ((current_bytes as f64) / 0.92) as u64;
    let probe = DirQuotaDiskProbe::new(&volume_root, capacity);

    let manager = DiskWatermarkManager::new(DiskWatermarkConfig {
        high_watermark: 0.85,
        low_watermark: 0.70,
    });
    let mut alerts = AlertDispatcher::new(MemoryAlertSink::new());
    let report = manager
        .check_and_cleanup(
            &volume_root,
            &work_legs,
            &mut ledger,
            &probe,
            &mut alerts,
            Utc::now(),
        )
        .unwrap();

    assert!(report.triggered);
    assert!(report.alert_emitted);
    assert_eq!(alerts.sink().alerts()[0].code, "disk_low");

    // Step 1: Closed clone `l_old` deleted; running clone `l_run` preserved!
    assert_eq!(report.deleted_clones, vec!["l_old".to_string()]);
    assert!(!work_legs.join("l_old").exists());
    assert!(work_legs.join("l_run/active.txt").exists());

    // Step 2: Oldest `raw_stream` blob deleted and logged via `blob.dropped`.
    assert!(
        report.dropped_blobs.contains(&raw_old_hash),
        "oldest raw_stream must be dropped"
    );
    assert!(ledger.read_blob(&raw_old_hash).is_err());

    let dropped_events: Vec<_> = ledger
        .all_events()
        .unwrap()
        .into_iter()
        .filter(|e| e.event_type == "blob.dropped")
        .collect();
    assert_eq!(dropped_events.len(), report.dropped_blobs.len());
    assert_eq!(dropped_events[0].data["kind"], "raw_stream");
    assert_eq!(dropped_events[0].data["reason"], "disk");

    // Evidence blobs MUST NEVER be deleted!
    assert!(ledger.read_blob(&brief_hash).is_ok());
    assert!(ledger.read_blob(&result_hash).is_ok());
    assert!(ledger.read_blob(&normal_stream_hash).is_ok());

    // Ledger still passes `verify()` because every deleted raw_stream has a `blob.dropped` event!
    assert!(ledger.verify().unwrap());

    // Tight capacity where even after all raw streams are gone, evidence keeps disk over watermark:
    // MUST refuse new legs and MUST NEVER delete evidence!
    let tiny_probe = DirQuotaDiskProbe::new(&volume_root, current_bytes / 2);
    let tight_report = manager
        .check_and_cleanup(
            &volume_root,
            &work_legs,
            &mut ledger,
            &tiny_probe,
            &mut alerts,
            Utc::now(),
        )
        .unwrap();
    assert!(
        !tight_report.allow_new_legs,
        "must refuse new legs above watermark"
    );
    assert!(ledger.read_blob(&brief_hash).is_ok());
    assert!(ledger.read_blob(&result_hash).is_ok());
    assert!(ledger.read_blob(&normal_stream_hash).is_ok());
    assert!(ledger.verify().unwrap());
}

// ============================================================================
// M1-10: Alerts & independent outside heartbeat (`hx-heartbeat`, M1-T01u)
// ============================================================================

#[test]
fn m1_10_alerts_dedup_resolution_privacy_and_delivery_logging() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(&tmp.path().join("home")).unwrap();
    ledger
        .append(
            "ledger.opened",
            "supervisor",
            json!({"pack": "toy", "schema": 1}),
        )
        .unwrap();

    // Privacy guard: reject paths, spaces, or private statements as record_id.
    assert!(validate_record_id(Some("/var/secret/path")).is_err());
    assert!(validate_record_id(Some("price 3.1 units")).is_err());
    assert!(validate_record_id(Some("q12")).is_ok());

    let sink = MemoryAlertSink::new();
    let mut dispatcher = AlertDispatcher::new(sink);
    let now = Utc::now();

    // First emit sends and logs `alert.sent`.
    let r1 = dispatcher
        .emit(
            AlertCode::QuestionFailedTwice,
            Some("q12"),
            now,
            Some(&mut ledger),
        )
        .unwrap();
    assert!(matches!(
        r1,
        AlertDispatchOutcome::Sent {
            delivered: true,
            ..
        }
    ));

    // Second emit for same `(code, record)` is deduplicated!
    let r2 = dispatcher
        .emit(
            AlertCode::QuestionFailedTwice,
            Some("q12"),
            now,
            Some(&mut ledger),
        )
        .unwrap();
    assert_eq!(r2, AlertDispatchOutcome::Deduplicated);
    assert_eq!(dispatcher.sink().count(), 1);

    // Different record id is NOT deduplicated.
    let r3 = dispatcher
        .emit(
            AlertCode::QuestionFailedTwice,
            Some("q13"),
            now,
            Some(&mut ledger),
        )
        .unwrap();
    assert!(matches!(
        r3,
        AlertDispatchOutcome::Sent {
            delivered: true,
            ..
        }
    ));
    assert_eq!(dispatcher.sink().count(), 2);

    // Resolve q12, then simulate failed delivery: still logs `alert.sent` with `delivered: false`.
    assert!(dispatcher.resolve(AlertCode::QuestionFailedTwice, Some("q12")));
    dispatcher.sink().set_failing(true);
    let r4 = dispatcher
        .emit(
            AlertCode::QuestionFailedTwice,
            Some("q12"),
            now,
            Some(&mut ledger),
        )
        .unwrap();
    assert!(matches!(
        r4,
        AlertDispatchOutcome::Sent {
            delivered: false,
            ..
        }
    ));

    let alert_events: Vec<_> = ledger
        .all_events()
        .unwrap()
        .into_iter()
        .filter(|e| e.event_type == "alert.sent")
        .collect();
    assert_eq!(alert_events.len(), 3);
    assert_eq!(alert_events[0].data["delivered"], Value::Bool(true));
    assert_eq!(alert_events[2].data["delivered"], Value::Bool(false));
    assert!(ledger.verify().unwrap());
}

#[test]
fn m1_t01u_outside_heartbeat_binary_sends_one_alert_when_supervisor_dead() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let mut ledger = Ledger::open(&home).unwrap();
    ledger
        .append(
            "ledger.opened",
            "supervisor",
            json!({"pack": "toy", "schema": 1}),
        )
        .unwrap();

    // Write a supervisor heartbeat event for 2027-01-10T08:02:00Z by appending a real event
    // via `emit_heartbeat` and also writing a controlled timestamped fixture log for deterministic
    // wall-clock window testing.
    emit_heartbeat(
        &mut ledger,
        "run-1",
        HeartbeatCounts {
            legs_running: 1,
            jobs_queued: 2,
            alerts_undelivered: 0,
        },
        true,
    )
    .unwrap();
    assert!(ledger.verify().unwrap());

    // Deterministic events.jsonl with controlled UTC timestamp for the 08:00 UTC fixed hour.
    let events_file = tmp.path().join("deterministic_events.jsonl");
    let initial_content = r#"{"v":1,"seq":1,"ts":"2027-01-10T08:02:00.000Z","type":"heartbeat.sent","by":"supervisor","data":{"delivered":true,"run":"run-1","legs_running":1,"jobs_queued":0,"alerts_undelivered":0}}
"#;
    fs::write(&events_file, initial_content).unwrap();

    let alert_file = tmp.path().join("push_alerts.jsonl");
    let state_file = tmp.path().join("heartbeat_watcher_state.json");
    let hb_bin = Path::new(env!("CARGO_BIN_EXE_hx-heartbeat"));

    let run_hb = |now_rfc3339: &str| {
        Command::new(hb_bin)
            .args([
                "--events",
                events_file.to_str().unwrap(),
                "--hour",
                "8",
                "--grace-minutes",
                "15",
                "--alert-file",
                alert_file.to_str().unwrap(),
                "--state-file",
                state_file.to_str().unwrap(),
                "--now",
                now_rfc3339,
                "--json",
            ])
            .output()
            .unwrap()
    };

    // 1. Same day after heartbeat -> OK (exit 0), zero alerts.
    let ok_out = run_hb("2027-01-10T08:20:00Z");
    assert_eq!(ok_out.status.code(), Some(0));
    assert!(!alert_file.exists());

    // 2. Next day inside 15-min grace window (08:10 UTC) -> WithinGrace (exit 0), zero alerts.
    let grace_out = run_hb("2027-01-11T08:10:00Z");
    assert_eq!(grace_out.status.code(), Some(0));
    assert!(!alert_file.exists());

    // 3. Supervisor is dead & not restarted: past grace window (08:16 UTC) -> exit 1, ONE alert!
    let miss_out = run_hb("2027-01-11T08:16:00Z");
    assert_eq!(miss_out.status.code(), Some(1));
    let raw_alerts = fs::read_to_string(&alert_file).unwrap();
    let lines: Vec<&str> = raw_alerts.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "must emit exactly one heartbeat_missed alert"
    );
    let alert: AlertPayload = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(alert.code, "heartbeat_missed");
    assert!(alert.record.is_none());
    assert!(!alert.text.contains('/'));

    // 4. Subsequent check while supervisor remains dead (08:45 UTC) -> exit 1, STILL ONE alert!
    let repeat_out = run_hb("2027-01-11T08:45:00Z");
    assert_eq!(repeat_out.status.code(), Some(1));
    let raw_alerts_2 = fs::read_to_string(&alert_file).unwrap();
    assert_eq!(
        raw_alerts_2.lines().count(),
        1,
        "must NOT send duplicate alerts while supervisor stays dead"
    );

    // 5. Verify `events.jsonl` was NEVER modified by `hx-heartbeat` (D1: strictly read-only!).
    assert_eq!(fs::read_to_string(&events_file).unwrap(), initial_content);

    // 6. Supervisor recovers and writes a new heartbeat -> watcher returns OK (exit 0).
    let recovered_content = format!(
        "{initial_content}{{\"v\":1,\"seq\":2,\"ts\":\"2027-01-11T08:50:00.000Z\",\"type\":\"heartbeat.sent\",\"by\":\"supervisor\",\"data\":{{\"delivered\":true,\"run\":\"run-2\"}}}}\n"
    );
    fs::write(&events_file, recovered_content).unwrap();
    let recovered_out = run_hb("2027-01-11T08:55:00Z");
    assert_eq!(recovered_out.status.code(), Some(0));

    // Also verify FileAlertSink works standalone.
    let sink_path = tmp.path().join("standalone_sink.jsonl");
    let file_sink = FileAlertSink::new(&sink_path);
    let mut disp = AlertDispatcher::new(file_sink);
    disp.emit(AlertCode::DiskLow, None, Utc::now(), None)
        .unwrap();
    assert_eq!(fs::read_to_string(&sink_path).unwrap().lines().count(), 1);
}

#[test]
fn m1_03_regression_brief_header_board_privacy_d35_evidence_and_d31_commit_check() {
    let tmp = TempDir::new().unwrap();
    let (source_git, base_commit) = seed_toy_repo(tmp.path());
    let home = tmp.path().join("home");
    let work_root = tmp.path().join("work");
    let layout = WorkerZoneLayout::new(&work_root, &source_git);

    let mut ledger = setup_ledger_with_question_and_leg(&home, &base_commit, "l_priv", "q_priv");

    // Create an open question and a sealed-to-gpt question alongside q_priv (private).
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q_open",
                "kind": "lift",
                "statement": "Open public question",
                "pool": "PUB",
                "class": "open",
                "card_allowance": 3,
                "origin": "watcher",
                "base": "b1",
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q_sealed",
                "kind": "build",
                "statement": "Sealed to gpt only",
                "pool": "SECRET_POOL",
                "class": "sealed",
                "sealed_to": "gpt",
                "card_allowance": 3,
                "origin": "owner",
                "base": "b1",
            }),
        )
        .unwrap();

    // Add a real trial `t1` under private question `q_priv` (D35: private measurement).
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s1",
                "use": "candidate",
                "question": "q_priv",
                "leg": "l_priv",
                "base": "b1",
                "base_artifact": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "artifact": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "evaluator_id": "eval-1",
                "protocol_version": 1,
                "judge_lock": "lock1",
            }),
        )
        .unwrap();
    ledger
        .append(
            "job.created",
            "bench",
            json!({
                "id": "j1",
                "series": "s1",
                "state": "done",
                "priority": 5,
                "commit": base_commit,
                "arms": [{"name":"a","role":"base","artifact":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}],
            }),
        )
        .unwrap();
    ledger
        .append(
            "trial.recorded",
            "bench",
            json!({
                "id": "t1",
                "job": "j1",
                "index": 1,
                "arm": "a",
                "artifact": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "lead_in": false,
                "score": 1500.5,
                "process_age_s": 5.0,
                "setup_s": 1.0,
                "path": "fast",
            }),
        )
        .unwrap();

    // 1. `parse_question_from_brief` supports space-separated spec header `LEG l1 | question q12 | ...` (05-work-lifecycle.md §8.3-8.4).
    let brief_spec = tmp.path().join("spec_brief.md");
    fs::write(
        &brief_spec,
        "LEG l1 | question q_open | kind build | base b1 | class open | allowance 3\n# Question\n",
    )
    .unwrap();
    assert_eq!(
        hx_bench::filedrop::parse_question_from_brief(&brief_spec).as_deref(),
        Some("q_open")
    );
    let brief_colon = tmp.path().join("colon_brief.md");
    fs::write(&brief_colon, "leg: l1 | question: q12 | base: b1\n").unwrap();
    assert_eq!(
        hx_bench::filedrop::parse_question_from_brief(&brief_colon).as_deref(),
        Some("q12")
    );
    let brief_eq = tmp.path().join("eq_brief.md");
    fs::write(&brief_eq, "question=q99\n").unwrap();
    assert_eq!(
        hx_bench::filedrop::parse_question_from_brief(&brief_eq).as_deref(),
        Some("q99")
    );

    // 2. Privacy filter on `facts board` and D35 gating in `evidence_exists_for_leg`.
    let open_clone = create_leg_clone(&layout, "l_open", &base_commit, None, None).unwrap();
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

    let mut proc = FileDropProcessor::new(DefaultFileDropHooks::new());
    let editable = vec!["solver/**".to_string()];

    // Open leg queries `facts board`: must ONLY see `q_open` (NEVER `q_priv` or `q_sealed`).
    let mut board_req = FileDropRequest::new("bd01", "facts", "q_open");
    board_req.topic = Some("board".to_string());
    fs::write(
        open_clone.outbox_dir.join("bd01.json"),
        serde_json::to_vec(&board_req).unwrap(),
    )
    .unwrap();
    let res = proc
        .process_outbox(&open_ctx, &source_git, &editable, &[], &mut ledger)
        .unwrap();
    let board = res[0].answer.board.as_ref().unwrap();
    assert_eq!(board.len(), 1);
    assert_eq!(board[0]["question"], "q_open");

    // Open leg submits a `note` claiming `origin: "derived"` citing private trial `t1`:
    // per D35, private measurements are NOT visible to open legs, so origin MUST downgrade to `guessed`!
    let mut note_req = FileDropRequest::new("nt_open", "note", "q_open");
    note_req.claim = Some(json!({
        "kind": "fact",
        "origin": "derived",
        "statement": "Attempt to probe private trial existence",
        "evidence": ["t1"],
    }));
    fs::write(
        open_clone.outbox_dir.join("nt_open.json"),
        serde_json::to_vec(&note_req).unwrap(),
    )
    .unwrap();
    let note_res = proc
        .process_outbox(&open_ctx, &source_git, &editable, &[], &mut ledger)
        .unwrap();
    assert_eq!(note_res[0].answer.status, "done");
    assert_eq!(
        note_res[0].answer.origin.as_deref(),
        Some("guessed"),
        "open leg must not validate private trial t1 as derived evidence (D35)"
    );

    // Private claude leg queries `facts board`: sees `q_open` and `q_priv`, NOT `q_sealed` (sealed to gpt).
    let priv_clone = create_leg_clone(&layout, "l_priv", &base_commit, None, None).unwrap();
    let priv_ctx = make_leg_ctx("l_priv", "q_priv", &base_commit, &priv_clone.clone_dir);
    let mut board_priv = FileDropRequest::new("bd02", "facts", "q_priv");
    board_priv.topic = Some("board".to_string());
    fs::write(
        priv_clone.outbox_dir.join("bd02.json"),
        serde_json::to_vec(&board_priv).unwrap(),
    )
    .unwrap();
    let res_priv = proc
        .process_outbox(&priv_ctx, &source_git, &editable, &[], &mut ledger)
        .unwrap();
    let board_priv_ids: Vec<&str> = res_priv[0]
        .answer
        .board
        .as_ref()
        .unwrap()
        .iter()
        .filter_map(|v| v["question"].as_str())
        .collect();
    assert!(board_priv_ids.contains(&"q_open"));
    assert!(board_priv_ids.contains(&"q_priv"));
    assert!(!board_priv_ids.contains(&"q_sealed"));

    // 3. D31 commit existence check in `handle_done`:
    //    - Non-existent commit SHA in result.json -> refused `result_invalid`!
    fs::write(
        &priv_clone.result_path,
        serde_json::to_string_pretty(&json!({
            "v": 1,
            "question": "q_priv",
            "answer": "partial",
            "summary": "Claiming nonexistent commit",
            "commit": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
            "evidence": ["t1"],
            "cards": [],
            "surprises": [],
            "unfinished": "",
        }))
        .unwrap(),
    )
    .unwrap();
    let done_bad = FileDropRequest::new("dn_bad", "done", "q_priv");
    fs::write(
        priv_clone.outbox_dir.join("dn_bad.json"),
        serde_json::to_vec(&done_bad).unwrap(),
    )
    .unwrap();
    let bad_res = proc
        .process_outbox(&priv_ctx, &source_git, &editable, &[], &mut ledger)
        .unwrap();
    assert_eq!(bad_res[0].answer.status, "refused");
    assert_eq!(bad_res[0].answer.reason.as_deref(), Some("result_invalid"));

    //    - Real commit SHA (`base_commit`) in result.json -> accepted (`done`)!
    fs::write(
        &priv_clone.result_path,
        serde_json::to_string_pretty(&json!({
            "v": 1,
            "question": "q_priv",
            "answer": "partial",
            "summary": "Referencing real base commit",
            "commit": base_commit,
            "evidence": ["t1"],
            "cards": [],
            "surprises": [],
            "unfinished": "",
        }))
        .unwrap(),
    )
    .unwrap();
    let done_ok = FileDropRequest::new("dn_ok", "done", "q_priv");
    fs::write(
        priv_clone.outbox_dir.join("dn_ok.json"),
        serde_json::to_vec(&done_ok).unwrap(),
    )
    .unwrap();
    let ok_res = proc
        .process_outbox(&priv_ctx, &source_git, &editable, &[], &mut ledger)
        .unwrap();
    assert_eq!(ok_res[0].answer.status, "done");
    assert_eq!(
        ok_res[0].answer.commit.as_deref(),
        Some(base_commit.as_str())
    );

    assert!(ledger.verify().unwrap());
    let _ = remove_tree_force(&work_root);
}
