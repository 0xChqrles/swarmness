//! Wave 2 regression tests for orchestration & supervision fixes in `crates/hx-bench`:
//! `alerts.rs`, `bin/hx_heartbeat.rs`, `host_faults.rs`, `watcher.rs`, `stacks.rs`,
//! `scheduler.rs`, and `supervisor.rs`.

use chrono::{Duration, TimeZone, Utc};
use hx_adapters::adapter::{Adapter, ClassifyContext};
use hx_adapters::clock::{Clock, TestClock};
use hx_adapters::quota::{CloseReason, ProviderState};
use hx_adapters::types::{
    Clearance, EndClass, LegStartSpec, ParsedStream, PreflightOutcome, ProviderKind, QuotaProbeRow,
    SessionHandle, StopReason,
};
use hx_adapters::AdapterError;
use hx_bench::alerts::{
    read_latest_heartbeat_timestamp, AlertCode, AlertDispatchOutcome, AlertDispatcher,
    AlertPayload, AlertSink, CommandAlertSink, HeartbeatCheckResult, HeartbeatWatcher,
    HeartbeatWatcherConfig, MemoryAlertSink,
};
use hx_bench::bench::{BenchService, OfficialItem, OfficialReadOutput};
use hx_bench::common::{JobState, Result as BenchResult};
use hx_bench::eval_agent::EvalAgent;
use hx_bench::host_faults::{
    DiskSpaceProbe, DiskUsage, DiskWatermarkConfig, DiskWatermarkManager, FakeNetworkProbe,
    SystemDiskSpaceProbe,
};
use hx_bench::owner_decisions::{OwnerDecision, MOST_LEGS};
use hx_bench::scheduler::{
    D16Action, ProviderSlot, SchedulePassInput, ScheduleRule, Scheduler, SchedulerConfig,
};
use hx_bench::stacks::{
    LiftPortOutcome, LiftPortRequest, PieceState, RegisterPieceRequest, StackManager,
};
use hx_bench::supervisor::{
    admit_owner_question, apply_owner_command, send_owner_command, write_stop_file, ControlRequest,
    ControlResponse, LegStateKind, OwnerCommand, ProviderRegistration, Supervisor,
    SupervisorConfig, SupervisorLock, TestHostClockBridge,
};
use hx_bench::watcher::{
    file_lift_question_if_admitted, BenchOfficialClient, OfficialClient, PollOutcome, PublicWatcher,
};
use hx_bench::worker_zone::seed_bare_repo_from_tree;
use hx_core::Ledger;
use hx_judge::Outcome;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};
use tempfile::TempDir;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn toy_pack_source_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("packs")
        .join("toy")
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@invalid")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@invalid")
        .stdin(Stdio::null())
        .output()
        .expect("git command");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        if sp.is_dir() {
            copy_dir_recursive(&sp, &dp);
        } else {
            fs::copy(&sp, &dp).unwrap();
            #[cfg(unix)]
            if let Ok(meta) = fs::metadata(&sp) {
                let _ = fs::set_permissions(&dp, meta.permissions());
            }
        }
    }
}

struct ToyHarness {
    _tmp: TempDir,
    pack_dir: PathBuf,
    repo_dir: PathBuf,
    bench: BenchService,
    eval_agent: EvalAgent,
    base_commit: String,
    base_id: String,
    base_artifact: String,
}

impl ToyHarness {
    fn new(run_sd: f64, arm_sd: f64) -> Self {
        let tmp = TempDir::new().unwrap();
        let home_dir = tmp.path().join("home");
        let pack_dir = tmp.path().join("pack");
        let repo_dir = tmp.path().join("repo");
        let eval_root = tmp.path().join("eval");
        copy_dir_recursive(&toy_pack_source_dir(), &pack_dir);

        let pack_toml_path = pack_dir.join("pack.toml");
        let pack_toml = fs::read_to_string(&pack_toml_path).unwrap().replace(
            "min_seconds_between_calls = 300",
            "min_seconds_between_calls = 0",
        );
        fs::write(&pack_toml_path, pack_toml).unwrap();

        fs::create_dir_all(repo_dir.join("solver")).unwrap();
        git(&repo_dir, &["init", "-b", "main"]);
        let base_toml = format!(
            "base = 100.0\nrun_sd = {run_sd}\narm_sd = {arm_sd}\nlineage = \"main\"\nwrong_all = false\n"
        );
        fs::write(repo_dir.join("solver/toy.toml"), base_toml).unwrap();
        git(&repo_dir, &["add", "."]);
        git(&repo_dir, &["commit", "-m", "initial base"]);
        let base_commit = git(&repo_dir, &["rev-parse", "HEAD"]);

        let eval_agent = EvalAgent::new(&eval_root, "eval-1").unwrap();
        let mut bench = BenchService::open(&home_dir, &pack_dir, &repo_dir).unwrap();
        let base_art = bench.prepare_base(&base_commit, &eval_agent).unwrap();
        let base_id = bench.state().base_ids[&base_commit].clone();

        Self {
            _tmp: tmp,
            pack_dir,
            repo_dir,
            bench,
            eval_agent,
            base_commit,
            base_id,
            base_artifact: base_art.hash,
        }
    }

    fn commit_toy_toml(&self, parent: &str, content: &str, msg: &str) -> String {
        git(&self.repo_dir, &["checkout", "--detach", parent]);
        fs::write(self.repo_dir.join("solver/toy.toml"), content).unwrap();
        git(&self.repo_dir, &["add", "solver/toy.toml"]);
        git(&self.repo_dir, &["commit", "-m", msg]);
        let sha = git(&self.repo_dir, &["rev-parse", "HEAD"]);
        git(&self.repo_dir, &["checkout", "main"]);
        sha
    }
}

struct MockOfficialClient {
    min_interval_s: u64,
    output: OfficialReadOutput,
    tree_files: BTreeMap<String, Vec<(String, String)>>,
}

impl MockOfficialClient {
    fn new(min_interval_s: u64) -> Self {
        Self {
            min_interval_s,
            output: OfficialReadOutput {
                v: 1,
                none: false,
                bar: Some(1500.0),
                step: Some(1.0),
                in_flight: Some(0),
                queue: Some(0),
                items: Vec::new(),
            },
            tree_files: BTreeMap::new(),
        }
    }
}

impl OfficialClient for MockOfficialClient {
    fn read_list(&mut self) -> BenchResult<OfficialReadOutput> {
        Ok(self.output.clone())
    }

    fn fetch_tree(&mut self, item_id: &str, out_dir: &Path) -> BenchResult<()> {
        fs::create_dir_all(out_dir)?;
        if let Some(files) = self.tree_files.get(item_id) {
            for (rel, content) in files {
                let p = out_dir.join(rel);
                if let Some(parent) = p.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(p, content)?;
            }
        } else {
            fs::write(out_dir.join("info.txt"), format!("item={item_id}\n"))?;
        }
        Ok(())
    }

    fn min_seconds_between_calls(&self) -> u64 {
        self.min_interval_s
    }
}

fn seed_ledger_with_base(tmp: &TempDir) -> (Ledger, String) {
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let art_hash = hx_core::sha256_hex(b"base-art");
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": art_hash,
                "commit": "base0001",
                "use": "base",
                "toolchain": "toy",
                "flags": "release",
            }),
        )
        .unwrap();
    let base_id = ledger.next_id("b").unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": base_id,
                "commit": "base0001",
                "artifact": art_hash,
                "origin": "public",
                "lineage": "main",
                "class": "open",
            }),
        )
        .unwrap();
    (ledger, base_id)
}

fn default_three_providers() -> Vec<ProviderSlot> {
    vec![
        ProviderSlot {
            provider: ProviderKind::Claude,
            family: "claude".to_string(),
            clearance: Clearance::Private,
            active_sessions: 0,
            session_limit: 2,
            available: true,
            quota_on_pace: true,
        },
        ProviderSlot {
            provider: ProviderKind::Codex,
            family: "gpt".to_string(),
            clearance: Clearance::Private,
            active_sessions: 0,
            session_limit: 2,
            available: true,
            quota_on_pace: true,
        },
        ProviderSlot {
            provider: ProviderKind::Agy,
            family: "gemini".to_string(),
            clearance: Clearance::Open,
            active_sessions: 0,
            session_limit: 2,
            available: true,
            quota_on_pace: true,
        },
    ]
}

// ---------------------------------------------------------------------------
// 1. #5 & #23: stacks.rs pure-EOF security + D5 no-worktree + watcher.rs UTF-8 / timeout / BarMoved
// ---------------------------------------------------------------------------

#[test]
fn stacks_pure_eof_rejects_traversal_symlink_midfile_and_uses_no_worktree() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    let content = (1..=10)
        .map(|i| format!("line-{i}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(repo.join("file.txt"), &content).unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);

    let mgr = StackManager::new(&repo);

    // 1. Path traversal patch (`+++ b/../../escaped.txt`) must be strictly refused and never write outside.
    let escaped = tmp.path().join("escaped.txt");
    fs::write(&escaped, "original\n").unwrap();
    let traversal_patch =
        b"--- a/../../escaped.txt\n+++ b/../../escaped.txt\n@@ -1,1 +1,2 @@\n original\n+pwned\n"
            .to_vec();
    assert!(mgr
        .apply_patches_to_new_commit(&base, &[traversal_patch], "bad traversal")
        .is_err());
    assert_eq!(fs::read_to_string(&escaped).unwrap(), "original\n");

    // 2. Mid-file pure-addition hunk (lines 2..3 of a 10-line file) must NEVER be appended to EOF!
    let mid_hunk_no_trailing =
        b"--- a/file.txt\n+++ b/file.txt\n@@ -2,2 +2,3 @@\n line-2\n line-3\n+MID_INSERT\n"
            .to_vec();
    // Apply a first EOF patch so `git apply` fails and exercises the fallback path.
    let eof_p1 =
        b"--- a/file.txt\n+++ b/file.txt\n@@ -9,2 +9,3 @@\n line-9\n line-10\n+EOF_1\n".to_vec();
    let eof_p2 =
        b"--- a/file.txt\n+++ b/file.txt\n@@ -9,2 +9,3 @@\n line-9\n line-10\n+EOF_2\n".to_vec();

    // Legitimate commutative EOF additions succeed!
    let stacked = mgr
        .apply_patches_to_new_commit(&base, &[eof_p1.clone(), eof_p2], "commutative eof")
        .expect("genuine EOF additions must succeed");
    let stacked_text = git(&repo, &["show", &format!("{stacked}:file.txt")]);
    assert!(stacked_text.contains("EOF_1"));
    assert!(stacked_text.contains("EOF_2"));

    // Mid-file hunk with wrong offset or trailing context (conflicting with an earlier mid-file edit
    // so `git apply` fails and invokes `apply_pure_eof_additions`) must be rejected instead of
    // silently appending to EOF!
    let mid_p1 =
        b"--- a/file.txt\n+++ b/file.txt\n@@ -2,3 +2,4 @@\n line-2\n+MID_A\n line-3\n line-4\n"
            .to_vec();
    let mid_hunk_trailing = b"--- a/file.txt\n+++ b/file.txt\n@@ -2,3 +2,4 @@\n line-2\n+MID_INSERT\n line-3\n line-4\n".to_vec();
    assert!(
        mgr.apply_patches_to_new_commit(&base, &[eof_p1, mid_hunk_no_trailing], "mid1")
            .is_err(),
        "mid-file pure-addition hunk must be rejected by pure-EOF fallback"
    );
    assert!(
        mgr.apply_patches_to_new_commit(&base, &[mid_p1, mid_hunk_trailing], "mid2")
            .is_err(),
        "mid-file hunk with trailing context must be rejected by pure-EOF fallback"
    );

    // 3. D5 check: `git worktree list` must show ONLY the main repo (never created a git worktree!).
    let wt_list = git(&repo, &["worktree", "list"]);
    assert_eq!(wt_list.lines().count(), 1);
}

#[test]
fn watcher_utf8_safety_word_boundary_corrupt_state_clock_back_u1_u10_bar_moved_and_timeout() {
    let tmp = TempDir::new().unwrap();
    let (mut ledger, base_id) = seed_ledger_with_base(&tmp);

    // 1. Corrupt `watcher_state.json` must be tolerated on open.
    fs::write(tmp.path().join("watcher_state.json"), "{corrupt json").unwrap();
    let mut watcher = PublicWatcher::open(tmp.path()).expect("corrupt state must not crash");

    // 2. Register a released piece with switch `"fast"` to test `_` word boundary & UTF-8 safety.
    let patch_hash = ledger.store_blob(b"diff").unwrap();
    ledger
        .append(
            "piece.changed",
            "bench",
            json!({
                "id": "p1",
                "state": "released",
                "patch": patch_hash,
                "switch": "fast",
                "class": "open",
            }),
        )
        .unwrap();

    // 3. Test multi-byte UTF-8 truncation & `_` boundary:
    //    `fast_mode` MUST NOT match switch `"fast"`, while `🦀` > 64KiB must NEVER panic on char boundary!
    let mut mock = MockOfficialClient::new(60);
    let t0 = Utc.with_ymd_and_hms(2026, 5, 1, 10, 0, 0).unwrap();
    let big_utf8 = "🦀".repeat(20_000) + "\nfast_mode = true\nmy_fast = 1\n";
    mock.tree_files.insert(
        "o-utf8".to_string(),
        vec![
            ("a.txt".to_string(), "🦀".repeat(8_000)),
            ("b.txt".to_string(), big_utf8),
        ],
    );
    mock.output.items.push(OfficialItem {
        id: "o-utf8".to_string(),
        tree: "tree/alpha".to_string(),
        parent: None,
        filed_at: Some(t0.to_rfc3339()),
        state: Some("scored".to_string()),
        score: Some(1501.0),
        scored_at: Some(t0.to_rfc3339()),
        ours: Some(false),
        mechanism: Some("🦀 uses fast_mode optimization".to_string()),
        conditions: None,
    });

    let mut alerts = AlertDispatcher::new(MemoryAlertSink::new());
    let out1 = watcher
        .poll_with_alerts(&mut mock, &mut ledger, t0, Some(&mut alerts))
        .unwrap();
    match out1 {
        PollOutcome::Synced {
            copies_detected, ..
        } => {
            assert!(
                copies_detected.is_empty(),
                "fast_mode / my_fast must not falsely match switch 'fast'"
            );
        }
        other => panic!("expected Synced, got {other:?}"),
    }
    assert_eq!(alerts.sink().count(), 0, "initial bar read is not BarMoved");

    // 4. Backward clock jump must NOT freeze rate limiting, and bar change MUST emit `BarMoved`!
    mock.output.bar = Some(1505.0);
    // Also add `"treealpha"` which previously collided with `"tree/alpha"` in `sanitize_tree_dir_name`!
    mock.output.items.push(OfficialItem {
        id: "o-collide".to_string(),
        tree: "treealpha".to_string(),
        parent: None,
        filed_at: Some(t0.to_rfc3339()),
        state: Some("scored".to_string()),
        score: Some(1502.0),
        scored_at: Some(t0.to_rfc3339()),
        ours: Some(false),
        mechanism: Some("distinct tree without slash".to_string()),
        conditions: None,
    });
    let t_back = t0 - Duration::seconds(120);
    let out2 = watcher
        .poll_with_alerts(&mut mock, &mut ledger, t_back, Some(&mut alerts))
        .unwrap();
    assert!(
        matches!(out2, PollOutcome::Synced { .. }),
        "backward clock jump must not freeze polling; got {out2:?}"
    );
    assert_eq!(alerts.sink().count(), 1);
    assert_eq!(alerts.sink().alerts()[0].code, AlertCode::BarMoved.as_str());

    // Verify no directory collision between `"tree/alpha"` and `"treealpha"`.
    let d1 = watcher.mirrored_tree_path("tree/alpha").unwrap();
    let d2 = watcher.mirrored_tree_path("treealpha").unwrap();
    assert_ne!(d1, d2, "distinct tree hashes must not collide on dir name");

    // 5. `file_lift_question_if_admitted` closure on `u90` must NOT block `u9`!
    let reason_cid = ledger.next_id("c").unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": reason_cid,
                "kind": "fact",
                "statement": "measured",
                "origin": "measured",
                "evidence": ["t1"],
                "class": "private",
                "base": base_id,
            }),
        )
        .unwrap();
    let cl_id = ledger.next_id("c").unwrap();
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": cl_id,
                "kind": "closure",
                "statement": "u90 closed",
                "origin": "derived",
                "evidence": [reason_cid],
                "class": "private",
                "base": base_id,
                "scope": "public item u90 on base",
                "form": "public item u90",
                "reason": reason_cid,
            }),
        )
        .unwrap();
    let q_u9 =
        file_lift_question_if_admitted(&mut ledger, "u9", "o-u9", "tree-u9-unique", Some(&base_id))
            .unwrap();
    assert!(
        q_u9.is_some(),
        "closure mentioning u90 must NOT block lift for u9"
    );
    let q_u90 = file_lift_question_if_admitted(
        &mut ledger,
        "u90",
        "o-u90",
        "tree-u90-unique",
        Some(&base_id),
    )
    .unwrap();
    assert!(
        q_u90.is_none(),
        "closure mentioning u90 MUST block lift for u90"
    );

    // 6. `BenchOfficialClient::with_timeout` kills a hung `./official` subprocess promptly.
    let mut h = ToyHarness::new(0.05, 0.01);
    let official_bin = h.pack_dir.join("official");
    fs::write(&official_bin, "#!/bin/sh\nsleep 30\n").unwrap();
    #[cfg(unix)]
    fs::set_permissions(&official_bin, fs::Permissions::from_mode(0o755)).unwrap();
    let mut client =
        BenchOfficialClient::new(&mut h.bench).with_timeout(StdDuration::from_millis(200));
    let start = Instant::now();
    let err = client.read_list().unwrap_err();
    assert!(
        start.elapsed() < StdDuration::from_secs(3),
        "hung official read took too long: {:?}",
        start.elapsed()
    );
    assert!(err.to_string().contains("timed out"), "err={err}");
}

// ---------------------------------------------------------------------------
// 2. #19 & #25: alerts.rs timeout, retry-on-failure, persistence, UTF-8 scan & hx-heartbeat
// ---------------------------------------------------------------------------

#[test]
fn alerts_timeout_retry_persistence_utf8_and_hx_heartbeat_dual_sink() {
    let tmp = TempDir::new().unwrap();

    // 1. CommandAlertSink bounded timeout kills hung webhook process group.
    let hung_script = tmp.path().join("hung_hook.sh");
    fs::write(&hung_script, "#!/bin/sh\nsleep 30\n").unwrap();
    #[cfg(unix)]
    fs::set_permissions(&hung_script, fs::Permissions::from_mode(0o755)).unwrap();
    let cmd_sink =
        CommandAlertSink::new(&hung_script, Vec::new()).with_timeout(StdDuration::from_millis(200));
    let payload = AlertPayload {
        code: AlertCode::DiskLow.as_str().to_string(),
        text: AlertCode::DiskLow.fixed_text().to_string(),
        record: None,
        at: Utc::now(),
    };
    let t0 = Instant::now();
    let res = cmd_sink.send(&payload);
    assert!(res.is_err());
    assert!(t0.elapsed() < StdDuration::from_secs(3));

    // 2. AlertDispatcher retries when delivered == false and persists active state across restarts.
    let state_file = tmp.path().join("alerts_state.json");
    let sink = MemoryAlertSink::new();
    sink.set_failing(true);
    let mut disp = AlertDispatcher::with_state_file(sink, &state_file);
    let now = Utc::now();
    let o1 = disp.emit(AlertCode::DiskLow, None, now, None).unwrap();
    assert!(matches!(
        o1,
        AlertDispatchOutcome::Sent {
            delivered: false,
            ..
        }
    ));
    assert!(!disp.is_active(AlertCode::DiskLow, None));
    assert_eq!(disp.undelivered_count(), 1);

    // Next attempt retries once sink recovers -> succeeds and becomes active!
    disp.sink().set_failing(false);
    let o2 = disp.emit(AlertCode::DiskLow, None, now, None).unwrap();
    assert!(matches!(
        o2,
        AlertDispatchOutcome::Sent {
            delivered: true,
            ..
        }
    ));
    assert!(disp.is_active(AlertCode::DiskLow, None));
    assert_eq!(disp.undelivered_count(), 0);

    // Restart: new AlertDispatcher loads persisted active set and deduplicates!
    let mut disp2 = AlertDispatcher::with_state_file(MemoryAlertSink::new(), &state_file);
    assert!(disp2.is_active(AlertCode::DiskLow, None));
    let o3 = disp2.emit(AlertCode::DiskLow, None, now, None).unwrap();
    assert_eq!(o3, AlertDispatchOutcome::Deduplicated);

    // 3. HeartbeatWatcher does NOT suppress retries on failed delivery.
    let hb_state = tmp.path().join("hb_state.json");
    let events_file = tmp.path().join("events.jsonl");
    let failing_sink = MemoryAlertSink::new();
    failing_sink.set_failing(true);
    let mut hb = HeartbeatWatcher::new(
        HeartbeatWatcherConfig {
            fixed_hours_utc: vec![8],
            grace_minutes: 15,
        },
        Some(hb_state.clone()),
    )
    .unwrap();
    let check_time = Utc.with_ymd_and_hms(2026, 6, 1, 8, 20, 0).unwrap();
    let r1 = hb
        .check_at(check_time, &events_file, &failing_sink)
        .unwrap();
    assert!(matches!(
        r1,
        HeartbeatCheckResult::MissedAlertSent {
            delivered: false,
            ..
        }
    ));
    failing_sink.set_failing(false);
    let r2 = hb
        .check_at(check_time, &events_file, &failing_sink)
        .unwrap();
    assert!(matches!(
        r2,
        HeartbeatCheckResult::MissedAlertSent {
            delivered: true,
            ..
        }
    ));
    assert_eq!(failing_sink.count(), 1);

    // 4. `read_latest_heartbeat_timestamp` tolerates invalid UTF-8 lines before valid lines.
    let mut raw = Vec::new();
    raw.extend_from_slice(b"\xff\xfeinvalid utf8 line\n");
    raw.extend_from_slice(
        br#"{"v":1,"seq":2,"ts":"2026-06-01T08:05:00Z","type":"heartbeat.sent","by":"supervisor","data":{}}"#,
    );
    raw.push(b'\n');
    fs::write(&events_file, raw).unwrap();
    let latest = read_latest_heartbeat_timestamp(&events_file).unwrap();
    assert_eq!(
        latest,
        Some(Utc.with_ymd_and_hms(2026, 6, 1, 8, 5, 0).unwrap())
    );

    // 5. `hx-heartbeat` binary honors BOTH `--alert-cmd` AND `--alert-file` and locks `--state-file`.
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_hx-heartbeat"));
    let cmd_out = tmp.path().join("cmd_received.jsonl");
    let hook = tmp.path().join("ok_hook.sh");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\ncat >> \"{}\"\necho >> \"{}\"\n",
            cmd_out.display(),
            cmd_out.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let alert_file = tmp.path().join("dual_alerts.jsonl");
    let empty_events = tmp.path().join("empty_events.jsonl");
    let state_f = tmp.path().join("dual_state.json");

    let status = Command::new(&bin)
        .args([
            "--events",
            empty_events.to_str().unwrap(),
            "--hour",
            "8",
            "--grace-minutes",
            "15",
            "--now",
            "2026-06-01T08:30:00Z",
            "--alert-cmd",
            hook.to_str().unwrap(),
            "--alert-file",
            alert_file.to_str().unwrap(),
            "--state-file",
            state_f.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1));
    assert!(
        fs::read_to_string(&cmd_out)
            .unwrap()
            .contains("heartbeat_missed"),
        "alert-cmd must receive alert"
    );
    assert!(
        fs::read_to_string(&alert_file)
            .unwrap()
            .contains("heartbeat_missed"),
        "alert-file must ALSO receive alert when --alert-cmd is set"
    );
    assert!(
        PathBuf::from(format!("{}.lock", state_f.display())).exists(),
        "state_file lock sidecar must be created"
    );
}

// ---------------------------------------------------------------------------
// 3. #20 & #23: host_faults.rs ENOSPC ordering, SHA-256 validation, protected blobs, statvfs
// ---------------------------------------------------------------------------

struct CloneOrderCheckSink {
    clone_path: PathBuf,
    clone_already_deleted: Arc<AtomicBool>,
}

impl AlertSink for CloneOrderCheckSink {
    fn send(&self, _alert: &AlertPayload) -> std::result::Result<(), String> {
        self.clone_already_deleted
            .store(!self.clone_path.exists(), Ordering::SeqCst);
        Ok(())
    }
}

struct DynamicDiskProbe {
    used_bytes: Arc<Mutex<u64>>,
    total_bytes: u64,
    clone_path: PathBuf,
}

impl DiskSpaceProbe for DynamicDiskProbe {
    fn usage(&self, _path: &Path) -> BenchResult<DiskUsage> {
        let base = *self.used_bytes.lock().unwrap();
        let extra = if self.clone_path.exists() { 200 } else { 0 };
        let used = (base + extra).min(self.total_bytes);
        Ok(DiskUsage {
            total_bytes: self.total_bytes,
            available_bytes: self.total_bytes.saturating_sub(used),
        })
    }
}

#[test]
fn host_faults_statvfs_spaces_delete_before_alert_sha256_validation_and_protected_blobs() {
    let tmp = TempDir::new().unwrap();

    // 1. `SystemDiskSpaceProbe` works cleanly on paths with spaces (POSIX `statvfs`).
    let spaced_dir = tmp.path().join("dir with spaces inside");
    fs::create_dir_all(&spaced_dir).unwrap();
    let usage = SystemDiskSpaceProbe.usage(&spaced_dir).unwrap();
    assert!(usage.total_bytes > 0);

    // 2. `DiskWatermarkManager` deletes closed clones BEFORE emitting `alert.sent`, validates
    //    64-char SHA-256 hex before slicing, and protects M5/M6/pack/release evidence blobs!
    let (mut ledger, base_id) = seed_ledger_with_base(&tmp);
    let work_legs = tmp.path().join("work_legs");
    let closed_clone = work_legs.join("l_old");
    fs::create_dir_all(&closed_clone).unwrap();
    fs::write(closed_clone.join("big.bin"), vec![0u8; 64]).unwrap();

    // Store a protected release/debrief blob AND a plain raw_stream blob.
    let protected_blob = ledger.store_blob(b"protected-evidence-blob").unwrap();
    let raw_only_blob = ledger.store_blob(b"droppable-raw-stream-blob").unwrap();
    let brief_blob = ledger.store_blob(b"brief-blob").unwrap();

    // Register `protected_blob` as a release `export_report` (and also reference it on a leg's `raw`).
    ledger
        .append(
            "release.changed",
            "release",
            json!({
                "id": "r1",
                "tree": "t1",
                "state": "staged",
                "export_report": protected_blob,
            }),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": "q1",
                "kind": "account",
                "statement": "test",
                "class": "open",
                "origin": "owner",
                "card_allowance": 3,
                "state": "open",
                "base": base_id,
            }),
        )
        .unwrap();
    for (lid, raw_h) in [
        ("l_old", protected_blob.as_str()),
        ("l_bad", "../../escape"),
        ("l_raw", raw_only_blob.as_str()),
    ] {
        ledger
            .append(
                "leg.started",
                "runner",
                json!({
                    "id": lid,
                    "question": "q1",
                    "family": "claude",
                    "provider": "claude",
                    "model": "m",
                    "tool_version": "1.0",
                    "base": base_id,
                    "commit": "base0001",
                    "brief": brief_blob,
                    "rule": 6,
                }),
            )
            .unwrap();
        ledger
            .append(
                "leg.ended",
                "runner",
                json!({
                    "id": lid,
                    "state": "closed",
                    "end_class": "OK",
                    "raw": raw_h,
                }),
            )
            .unwrap();
    }

    let clone_deleted_before_alert = Arc::new(AtomicBool::new(false));
    let sink = CloneOrderCheckSink {
        clone_path: closed_clone.clone(),
        clone_already_deleted: clone_deleted_before_alert.clone(),
    };
    let mut alerts = AlertDispatcher::new(sink);
    let probe = DynamicDiskProbe {
        used_bytes: Arc::new(Mutex::new(800)), // 800 + 200 = 1000 (100% -> 80% after clone delete > 75% low watermark)
        total_bytes: 1000,
        clone_path: closed_clone.clone(),
    };
    let mgr = DiskWatermarkManager::new(DiskWatermarkConfig {
        high_watermark: 0.85,
        low_watermark: 0.75,
    });
    let rep = mgr
        .check_and_cleanup(
            tmp.path(),
            &work_legs,
            &mut ledger,
            &probe,
            &mut alerts,
            Utc::now(),
        )
        .unwrap();

    assert!(rep.triggered);
    assert!(
        clone_deleted_before_alert.load(Ordering::SeqCst),
        "closed clone MUST be deleted BEFORE alert.sent is dispatched"
    );
    assert!(rep.deleted_clones.contains(&"l_old".to_string()));
    assert!(
        rep.dropped_blobs.contains(&raw_only_blob),
        "unprotected raw_stream blob should be dropped"
    );
    assert!(
        !rep.dropped_blobs.contains(&protected_blob),
        "release export_report blob must NEVER be dropped even if also referenced as raw_hash"
    );
    assert!(
        ledger.read_blob(&protected_blob).is_ok(),
        "protected blob must still exist on disk"
    );
}

// ---------------------------------------------------------------------------
// 4. #20, #23, #25: scheduler.rs Rule 2 break, D16/D17/D19/D62, stale dedup, reopen ts, base filter
// ---------------------------------------------------------------------------

#[test]
fn scheduler_wave2_fixes_rule2_d16_d17_d62_d19_stale_dedup_reopen_ts_and_zero_job_len() {
    let tmp = TempDir::new().unwrap();
    let (mut ledger, base_id) = seed_ledger_with_base(&tmp);

    // 1. `job_length_minutes = 0.0` clamped to >= 0.1 so rank is always finite.
    let sched_zero = Scheduler::new(SchedulerConfig {
        job_length_minutes: 0.0,
        ..SchedulerConfig::default()
    });
    let (_cr, expected_mins) = sched_zero
        .learn_ranking_parameters(&ledger, "build")
        .unwrap();
    assert!(expected_mins.is_finite() && expected_mins >= 0.1);

    let sched = Scheduler::new(SchedulerConfig::default());

    // 2. Old fact created BEFORE closure must NOT reopen that closure!
    let old_fact = ledger.next_id("c").unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": old_fact,
                "kind": "fact",
                "statement": "Pre-existing fact",
                "origin": "measured",
                "evidence": ["t1"],
                "class": "private",
                "base": base_id,
            }),
        )
        .unwrap();
    let pre_touch = ledger.next_id("c").unwrap();
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": pre_touch,
                "kind": "fact",
                "statement": "Fact added BEFORE closure 2",
                "origin": "derived",
                "evidence": [old_fact],
                "class": "private",
                "base": base_id,
            }),
        )
        .unwrap();
    let cl_2 = ledger.next_id("c").unwrap();
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": cl_2,
                "kind": "closure",
                "statement": "Closure 2 written AFTER pre_touch",
                "origin": "derived",
                "evidence": [old_fact],
                "class": "private",
                "base": base_id,
                "scope": "form B",
                "form": "form B",
                "reason": old_fact,
                "depends_on": [old_fact],
                "pool": "pool_b",
            }),
        )
        .unwrap();
    let reopened = sched.detect_and_file_reopenings(&mut ledger).unwrap();
    assert!(
        reopened.is_empty(),
        "pre-existing fact added before closure must NOT reopen it; got {reopened:?}"
    );

    // 3. Stale-price dedup + obsolete-base card filtering + Rule 2 pass break.
    let stale_price = ledger.next_id("c").unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": stale_price,
                "kind": "price",
                "statement": "old base price",
                "origin": "measured",
                "evidence": ["s0"],
                "class": "private",
                "base": base_id,
                "removed": "old_pool",
                "value": 2.0,
                "pool": "old_pool",
            }),
        )
        .unwrap();
    // Add two cards on old `base_id` before promoting `b2`.
    for i in 1..=2 {
        let cid = ledger.next_id("c").unwrap();
        ledger
            .append(
                "claim.added",
                "runner",
                json!({
                    "id": cid,
                    "kind": "card",
                    "statement": format!("old card {i}"),
                    "origin": "derived",
                    "evidence": ["t1"],
                    "class": "private",
                    "base": base_id,
                    "pool": "obsolete_pool",
                    "mechanism": format!("mech {i}"),
                    "count": "1",
                    "cheapest_test": "pair",
                }),
            )
            .unwrap();
    }
    let q_stale = ledger.next_id("q").unwrap();
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": q_stale,
                "kind": "build",
                "statement": "build on old price",
                "pool": "old_pool",
                "price": stale_price,
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "state": "open",
                "base": base_id,
            }),
        )
        .unwrap();

    // Promote new base `b2` (staling `stale_price` and making `obsolete_pool` cards obsolete).
    let art2 = hx_core::sha256_hex(b"base-art-2");
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": art2,
                "commit": "base0002",
                "use": "base",
                "toolchain": "toy",
                "flags": "release",
            }),
        )
        .unwrap();
    let b2 = ledger.next_id("b").unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": b2,
                "commit": "base0002",
                "artifact": art2,
                "origin": "public",
                "lineage": "main",
                "parent": base_id,
                "class": "open",
            }),
        )
        .unwrap();

    // Add a fresh priced build AND a Rule 2 `base_account:b2` question.
    let fresh_p = ledger.next_id("c").unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": fresh_p,
                "kind": "price",
                "statement": "fresh price on b2",
                "origin": "measured",
                "evidence": ["s2"],
                "class": "private",
                "base": b2,
                "removed": "hot_pool",
                "value": 1.5,
                "pool": "hot_pool",
            }),
        )
        .unwrap();
    let q_fresh_build = ledger.next_id("q").unwrap();
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": q_fresh_build,
                "kind": "build",
                "statement": "build on b2",
                "pool": "hot_pool",
                "price": fresh_p,
                "class": "private",
                "origin": "owner",
                "card_allowance": 3,
                "state": "open",
                "base": b2,
            }),
        )
        .unwrap();
    let q_base_acct = ledger.next_id("q").unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": q_base_acct,
                "kind": "account",
                "statement": "account for b2",
                "pool": format!("base_account:{b2}"),
                "class": "private",
                "origin": "scheduler",
                "card_allowance": 3,
                "state": "open",
                "base": b2,
            }),
        )
        .unwrap();

    // Schedule pass with 3 free slots: MUST break after Rule 2 account (zero build legs in same pass!),
    // MUST NOT file obsolete-base combine, and MUST log `stale_price` once only across repeated passes!
    let pass1 = sched
        .schedule_pass(
            &mut ledger,
            &SchedulePassInput {
                providers: default_three_providers(),
                fleet_size: 3,
                free_slots: 3,
                active_card_lanes: 0,
                d17_lane_occupied: false,
                conflicting_piece_pairs: vec![],
            },
        )
        .unwrap();
    assert!(
        pass1.combine_questions_filed.is_empty(),
        "obsolete-base cards must not file combines on new base"
    );
    assert_eq!(
        pass1.assignments.len(),
        1,
        "Rule 2 must break pass so no build starts in same pass"
    );
    assert_eq!(pass1.assignments[0].rule, ScheduleRule::Rule2NewBase);
    assert_eq!(pass1.assignments[0].question_id, q_base_acct);

    // Run a 2nd schedule pass -> `start.refused(stale_price)` must NOT be duplicated!
    let _pass2 = sched
        .schedule_pass(
            &mut ledger,
            &SchedulePassInput {
                providers: default_three_providers(),
                fleet_size: 3,
                free_slots: 3,
                active_card_lanes: 0,
                d17_lane_occupied: false,
                conflicting_piece_pairs: vec![],
            },
        )
        .unwrap();
    let stale_refused_events = ledger
        .all_events()
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.event_type == "start.refused"
                && e.data.get("reason").and_then(Value::as_str) == Some("stale_price")
        })
        .count();
    assert_eq!(
        stale_refused_events, 1,
        "stale_price start.refused must be deduplicated across ticks"
    );

    // Close Rule 2 account question so we can test D17/D62 and D16.
    ledger
        .append(
            "question.changed",
            "runner",
            json!({"id": q_base_acct, "state": "closed", "answer": "decisive"}),
        )
        .unwrap();

    // 4. D17 / D62: strategist-originated question with LARGER price must NEVER capture D17!
    let strat_price = ledger.next_id("c").unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": strat_price,
                "kind": "price",
                "statement": "strategist huge pool",
                "origin": "measured",
                "evidence": ["s3"],
                "class": "private",
                "base": b2,
                "removed": "strat_pool",
                "value": 9.9,
                "pool": "strat_pool",
            }),
        )
        .unwrap();
    let q_strat = ledger.next_id("q").unwrap();
    ledger
        .append(
            "question.created",
            "owner",
            json!({
                "id": q_strat,
                "kind": "build",
                "statement": "strategist build",
                "pool": "strat_pool",
                "price": strat_price,
                "class": "private",
                "origin": "strategist",
                "card_allowance": 3,
                "state": "open",
                "base": b2,
            }),
        )
        .unwrap();

    let pass_d17 = sched
        .schedule_pass(
            &mut ledger,
            &SchedulePassInput {
                providers: default_three_providers(),
                fleet_size: 2,
                free_slots: 1,
                active_card_lanes: 0,
                d17_lane_occupied: false,
                conflicting_piece_pairs: vec![],
            },
        )
        .unwrap();
    assert_eq!(pass_d17.assignments.len(), 1);
    assert!(pass_d17.assignments[0].is_d17_largest_pool);
    assert_eq!(
        pass_d17.assignments[0].question_id, q_fresh_build,
        "D17 must reject origin='strategist' even with higher price"
    );

    // 5. D16: AUTH/DENIED don't count; busy untried family causes wait instead of ChangeDesign.
    let brief_h = ledger.store_blob(b"b").unwrap();
    for (i, ec) in ["OK", "OK", "AUTH", "DENIED"].iter().enumerate() {
        let lid = format!("l_d16_{i}");
        ledger
            .append(
                "leg.started",
                "runner",
                json!({
                    "id": lid,
                    "question": q_fresh_build,
                    "family": "claude",
                    "provider": "claude",
                    "model": "m",
                    "tool_version": "1",
                    "base": b2,
                    "commit": "base0002",
                    "brief": brief_h,
                    "rule": 5,
                }),
            )
            .unwrap();
        ledger
            .append(
                "leg.ended",
                "runner",
                json!({
                    "id": lid,
                    "state": "closed",
                    "end_class": ec,
                }),
            )
            .unwrap();
    }
    // Only 2 qualifying ended legs (AUTH and DENIED excluded!) -> D16 must NOT fire yet!
    let pass_no_d16 = sched
        .schedule_pass(
            &mut ledger,
            &SchedulePassInput {
                providers: default_three_providers(),
                fleet_size: 1,
                free_slots: 1,
                active_card_lanes: 0,
                d17_lane_occupied: false,
                conflicting_piece_pairs: vec![],
            },
        )
        .unwrap();
    // Drop q_strat so q_fresh_build is selected.
    ledger
        .append(
            "question.changed",
            "owner",
            json!({"id": q_strat, "state": "closed", "answer": "dropped"}),
        )
        .unwrap();
    let _ = pass_no_d16;
    let pass_2q = sched
        .schedule_pass(
            &mut ledger,
            &SchedulePassInput {
                providers: default_three_providers(),
                fleet_size: 1,
                free_slots: 1,
                active_card_lanes: 0,
                d17_lane_occupied: false,
                conflicting_piece_pairs: vec![],
            },
        )
        .unwrap();
    assert_eq!(pass_2q.assignments[0].question_id, q_fresh_build);
    assert_eq!(
        pass_2q.assignments[0].d16_action,
        D16Action::None,
        "AUTH and DENIED legs must not count toward D16"
    );

    // Add 3rd qualifying ended leg on `claude`; now make `gpt` BUSY (active_sessions == session_limit)
    // while `claude` is free -> D16 MUST wait for busy untried `gpt` instead of running `claude` with ChangeDesign!
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_d16_third",
                "question": q_fresh_build,
                "family": "claude",
                "provider": "claude",
                "model": "m",
                "tool_version": "1",
                "base": b2,
                "commit": "base0002",
                "brief": brief_h,
                "rule": 5,
            }),
        )
        .unwrap();
    ledger
        .append(
            "leg.ended",
            "runner",
            json!({
                "id": "l_d16_third",
                "state": "closed",
                "end_class": "OK",
            }),
        )
        .unwrap();

    let mut busy_gpt_providers = default_three_providers();
    busy_gpt_providers[1].active_sessions = busy_gpt_providers[1].session_limit; // gpt busy!
    let pass_wait_busy = sched
        .schedule_pass(
            &mut ledger,
            &SchedulePassInput {
                providers: busy_gpt_providers,
                fleet_size: 1,
                free_slots: 1,
                active_card_lanes: 0,
                d17_lane_occupied: false,
                conflicting_piece_pairs: vec![],
            },
        )
        .unwrap();
    assert!(
        pass_wait_busy
            .assignments
            .iter()
            .all(|a| a.question_id != q_fresh_build),
        "D16 must wait for busy untried family 'gpt' instead of falling back to 'claude'"
    );
}

// ---------------------------------------------------------------------------
// 5. #8, #20, #23: stacks.rs source hydration, base_ids sync, no Ready leak, lift Level closure
// ---------------------------------------------------------------------------

#[test]
fn stacks_hydrates_sources_syncs_promoted_base_and_emits_lift_level_closure() {
    let mut h = ToyHarness::new(0.02, 0.005);
    let mgr = StackManager::new(&h.repo_dir);
    let base_toml = fs::read_to_string(h.repo_dir.join("solver/toy.toml")).unwrap();

    // 1. Register a piece, reload via `load_active_pieces`, verify `source_commit` is hydrated!
    let p1_toml = format!(
        "{base_toml}\n[[piece]]\nswitch = \"SW1\"\ngain = 0.6\nofficial_gain = 0.6\nfallback = false\nblind = false\n"
    );
    let c1 = h.commit_toy_toml(&h.base_commit, &p1_toml, "sw1");
    let patch1 = mgr.diff_between_commits(&h.base_commit, &c1).unwrap();
    let registered = mgr
        .register_piece(
            &mut h.bench,
            RegisterPieceRequest {
                switch: "SW1".to_string(),
                patch_bytes: patch1,
                state: PieceState::Provisional,
                question: None,
                value: Some(0.6),
                se: Some(0.05),
                base: Some(h.base_id.clone()),
                verdict: None,
                class: "private".to_string(),
                sealed_to: None,
                source_commit: Some(c1.clone()),
                source_artifact: None,
            },
        )
        .unwrap();

    let loaded = StackManager::load_active_pieces(h.bench.ledger()).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].id, registered.id);
    assert_eq!(
        loaded[0].source_commit.as_deref(),
        Some(c1.as_str()),
        "load_active_pieces must hydrate source_commit"
    );

    // 2. Confirm stack -> promoted base MUST immediately appear in `bench.state().base_ids`!
    let rep = mgr
        .confirm_stack(
            &mut h.bench,
            &h.eval_agent,
            &h.base_id,
            &h.base_commit,
            &h.base_artifact,
            "main",
            "eval-1",
            &loaded,
        )
        .unwrap();
    let promoted_id = rep.promoted_base_id.expect("stack should be promoted");
    assert_eq!(
        h.bench
            .state()
            .base_ids
            .get(&rep.stack_commit)
            .map(String::as_str),
        Some(promoted_id.as_str()),
        "confirm_stack must sync promoted base into bench.state().base_ids"
    );
    // Zero leaked `JobState::Ready` jobs left in `bench.state().jobs`!
    assert!(
        h.bench
            .state()
            .jobs
            .values()
            .all(|j| j.state != JobState::Ready),
        "no leaked Ready jobs may remain after stack confirmation"
    );

    // 3. Port a zero-gain lift -> Outcome::Level MUST emit a closure claim!
    let zero_toml = format!(
        "{}\n[[piece]]\nswitch = \"ZERO_LIFT\"\ngain = 0.0\nofficial_gain = 0.0\nfallback = false\nblind = false\n",
        git(&h.repo_dir, &["show", &format!("{}:solver/toy.toml", rep.stack_commit)])
    );
    let c_zero = h.commit_toy_toml(&rep.stack_commit, &zero_toml, "zero lift");
    let zero_patch = mgr
        .diff_between_commits(&rep.stack_commit, &c_zero)
        .unwrap();
    let lift_qid = h.bench.ledger().next_id("q").unwrap();
    h.bench
        .ledger_mut()
        .append(
            "question.created",
            "watcher",
            json!({
                "id": lift_qid,
                "kind": "lift",
                "statement": "port zero lift",
                "class": "open",
                "origin": "watcher",
                "card_allowance": 3,
                "state": "open",
                "base": h.base_id,
            }),
        )
        .unwrap();
    let lift_out = mgr
        .port_lift_patch(
            &mut h.bench,
            &h.eval_agent,
            LiftPortRequest {
                lift_question_id: lift_qid,
                public_item_id: "u77".to_string(),
                switch: "ZERO_LIFT".to_string(),
                patch_bytes: zero_patch,
                source_commit: Some(c_zero),
                source_artifact: None,
                champion_commit: rep.stack_commit.clone(),
                champion_artifact: rep.stack_artifact.clone(),
                champion_base_id: promoted_id,
                evaluator_id: "eval-1".to_string(),
            },
        )
        .unwrap();
    match lift_out {
        LiftPortOutcome::Measured { verdict, .. } => {
            if matches!(verdict.verdict.outcome, Outcome::Level | Outcome::Worse) {
                let closures: i64 = h
                    .bench
                    .ledger()
                    .connection()
                    .query_row(
                        "SELECT COUNT(*) FROM claim WHERE kind = 'closure' AND verdict = ?1",
                        [&verdict.id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    closures, 1,
                    "lift Level/Worse verdict must emit a closure claim"
                );
            }
        }
        other => panic!("expected Measured lift outcome, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 6. #7, #8, #20, #23, #25: supervisor.rs clock jump, verdict close, STOP, check/measure, restart
// ---------------------------------------------------------------------------

struct DummyAdapter {
    provider: ProviderKind,
    clock: Arc<dyn Clock>,
    probe_calls: Arc<AtomicUsize>,
    running_pids: Arc<Mutex<BTreeMap<String, std::process::Child>>>,
}

impl DummyAdapter {
    fn new(provider: ProviderKind, clock: Arc<dyn Clock>) -> (Self, Arc<AtomicUsize>) {
        let probes = Arc::new(AtomicUsize::new(0));
        (
            Self {
                provider,
                clock,
                probe_calls: probes.clone(),
                running_pids: Arc::new(Mutex::new(BTreeMap::new())),
            },
            probes,
        )
    }
}

impl Adapter for DummyAdapter {
    fn tool_name(&self) -> &str {
        self.provider.as_str()
    }

    fn preflight(&self) -> PreflightOutcome {
        PreflightOutcome::ok(
            self.provider.as_str(),
            "1.0.0",
            if self.provider == ProviderKind::Agy {
                Clearance::Open
            } else {
                Clearance::Private
            },
            self.clock.now(),
        )
    }

    fn start(&self, spec: &LegStartSpec) -> std::result::Result<SessionHandle, AdapterError> {
        fs::create_dir_all(&spec.raw_dir).unwrap();
        let raw_stdout = spec.raw_dir.join("stdout.jsonl");
        let raw_stderr = spec.raw_dir.join("stderr.txt");
        fs::write(&raw_stdout, b"{\"type\":\"init\"}\n").unwrap();
        fs::write(&raw_stderr, b"").unwrap();
        let child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(AdapterError::Io)?;
        let pid = child.id();
        self.running_pids
            .lock()
            .unwrap()
            .insert(spec.leg.clone(), child);
        Ok(SessionHandle {
            leg: spec.leg.clone(),
            tool: self.provider.as_str().to_string(),
            tool_version: "1.0.0".to_string(),
            pid,
            pgid: pid,
            session: Some(format!("sess-{}", spec.leg)),
            clone: spec.clone.clone(),
            raw_stdout,
            raw_stderr,
            started_at: self.clock.now(),
            stopped_by_harness: None,
            exit_code: None,
            signal: None,
            pack_env: BTreeMap::new(),
        })
    }

    fn resume(
        &self,
        _handle: &SessionHandle,
        _msg: &str,
    ) -> std::result::Result<SessionHandle, AdapterError> {
        Err(AdapterError::ProbeFailed("no resume".into()))
    }

    fn stop(
        &self,
        handle: &mut SessionHandle,
        reason: StopReason,
    ) -> std::result::Result<(), AdapterError> {
        handle.stopped_by_harness = Some(reason);
        if let Some(mut c) = self.running_pids.lock().unwrap().remove(&handle.leg) {
            let _ = c.kill();
            let _ = c.wait();
        }
        handle.exit_code = Some(0);
        Ok(())
    }

    fn try_wait(&self, handle: &mut SessionHandle) -> std::result::Result<bool, AdapterError> {
        let mut map = self.running_pids.lock().unwrap();
        if let Some(c) = map.get_mut(&handle.leg) {
            if let Some(st) = c.try_wait().map_err(AdapterError::Io)? {
                handle.exit_code = st.code().or(Some(0));
                map.remove(&handle.leg);
                return Ok(true);
            }
            return Ok(false);
        }
        Ok(true)
    }

    fn events(&self, _handle: &SessionHandle) -> std::result::Result<ParsedStream, AdapterError> {
        Ok(ParsedStream::default())
    }

    fn classify(
        &self,
        handle: &SessionHandle,
        ctx: &ClassifyContext,
    ) -> std::result::Result<EndClass, AdapterError> {
        if handle.stopped_by_harness == Some(StopReason::Hung) {
            return Ok(EndClass::Hung);
        }
        if handle.stopped_by_harness == Some(StopReason::Verdict)
            || handle.stopped_by_harness == Some(StopReason::OwnerStop)
            || ctx.artifact_valid
        {
            return Ok(EndClass::Ok);
        }
        Ok(EndClass::Ok)
    }

    fn probe_quota(&self) -> std::result::Result<Vec<QuotaProbeRow>, AdapterError> {
        self.probe_calls.fetch_add(1, Ordering::SeqCst);
        let now = self.clock.now();
        Ok(vec![QuotaProbeRow {
            provider: self.provider.as_str().to_string(),
            window: "week".to_string(),
            used_fraction: Some(0.10),
            resets_at: Some(now + Duration::hours(120)),
            window_duration_secs: Some(7 * 86_400),
            source: "dummy".to_string(),
            observed_at: now,
        }])
    }
}

struct PlentyDiskProbe;

impl DiskSpaceProbe for PlentyDiskProbe {
    fn usage(&self, _path: &Path) -> BenchResult<DiskUsage> {
        Ok(DiskUsage {
            total_bytes: 1_000_000_000,
            available_bytes: 900_000_000,
        })
    }
}

#[test]
fn supervisor_wave2_sleep_jump_verdict_close_stop_check_measure_and_restart() {
    let tmp = TempDir::new().unwrap();
    let home_dir = tmp.path().join("home");
    let work_dir = tmp.path().join("work");
    let pack_dir = tmp.path().join("pack");
    let seed_tree = tmp.path().join("seed_tree");
    let repo_dir = tmp.path().join("source.git");
    let eval_root = tmp.path().join("eval");
    copy_dir_recursive(&toy_pack_source_dir(), &pack_dir);

    fs::create_dir_all(seed_tree.join("solver")).unwrap();
    fs::write(
        seed_tree.join("solver/toy.toml"),
        "base = 100.0\nrun_sd = 0.02\narm_sd = 0.005\nlineage = \"main\"\nwrong_all = false\n",
    )
    .unwrap();
    let base_commit = seed_bare_repo_from_tree(&repo_dir, &seed_tree, "initial base").unwrap();

    let eval_agent = EvalAgent::new(&eval_root, "eval-1").unwrap();
    let base_id = {
        let mut bench = BenchService::open(&home_dir, &pack_dir, &repo_dir).unwrap();
        let _ = bench.prepare_base(&base_commit, &eval_agent).unwrap();
        bench.state().base_ids[&base_commit].clone()
    };

    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 8, 0, 0).unwrap();
    let clock = Arc::new(TestClock::new(t0));
    let host_clock = Arc::new(TestHostClockBridge::new(clock.clone()));
    let net = Arc::new(FakeNetworkProbe::new(true));

    let (codex_adapter, codex_probes) = DummyAdapter::new(ProviderKind::Codex, clock.clone());
    let mut cfg = SupervisorConfig::new(&home_dir, &work_dir, &pack_dir, &repo_dir, &eval_root);
    cfg.provider_name = "codex".to_string();
    cfg.family_name = "gpt".to_string();
    cfg.model_name = "gpt-5".to_string();
    cfg.session_ceiling = 2;
    cfg.fleet_ceiling = 2;

    let reg = ProviderRegistration::new(
        ProviderKind::Codex,
        "gpt-5",
        vec!["week".to_string()],
        2,
        Box::new(codex_adapter),
    );
    let mut sup = Supervisor::start_multi(
        cfg.clone(),
        vec![reg],
        clock.clone(),
        host_clock.clone(),
        net.clone(),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .unwrap();

    // Grant lease & open a build question `q1`.
    apply_owner_command(
        &home_dir,
        sup.ledger_mut(),
        "lease1",
        &OwnerCommand::Lease {
            duration_secs: Some(24 * 3600),
            off: false,
        },
        t0,
    )
    .unwrap();
    let q1 = admit_owner_question(
        sup.ledger_mut(),
        "build",
        "Build speedup",
        Some("pool1"),
        None,
        "private",
        None,
    )
    .unwrap()
    .unwrap();

    let r1 = sup.tick().unwrap();
    assert_eq!(r1.dispatched_legs.len(), 1);
    let l1 = r1.dispatched_legs[0].clone();

    // Verify pid.json exists right after dispatch.
    assert!(home_dir.join("legs").join(&l1).join("pid.json").exists());

    // 1. Host sleep (2-hour wall clock jump while online!) MUST NOT kill `l1` as HUNG or Ceiling!
    let probes_before_sleep = codex_probes.load(Ordering::SeqCst);
    host_clock.inject_wall_jump(Duration::hours(2));
    let r_jump = sup.tick().unwrap();
    assert!(
        r_jump.finalized_legs.is_empty() && sup.active_legs().contains_key(&l1),
        "2h host sleep jump while online must NOT kill running leg as HUNG/Ceiling"
    );
    // Codex quota probe must have been skipped while `l1` is running on codex (D4)!
    assert_eq!(
        codex_probes.load(Ordering::SeqCst),
        probes_before_sleep,
        "codex must not be probed while a codex leg is running"
    );

    // 2. `./ask check` (`pending_checks`) is drained and answered `done` with `exact: true`,
    //    without leaking a `Ready` job!
    let leg_clone = sup.active_legs()[&l1].clone_dir.clone();
    let check_req = json!({
        "v": 1,
        "id": "chk01",
        "verb": "check",
        "question": q1,
    });
    fs::write(
        leg_clone.join("outbox").join("chk01.json"),
        serde_json::to_vec(&check_req).unwrap(),
    )
    .unwrap();
    let _ = sup.tick().unwrap();
    let chk_ans: Value = serde_json::from_str(
        &fs::read_to_string(leg_clone.join("inbox").join("chk01.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(chk_ans["status"], "done");
    assert_eq!(chk_ans["final"], true);
    assert_eq!(chk_ans["exact"], true);
    assert!(
        sup.bench()
            .state()
            .jobs
            .values()
            .all(|j| j.state != JobState::Ready),
        "./ask check must not leak a Ready timed job"
    );

    // 3. `./ask measure` with invalid blind_spot -> immediately refused in `inbox/<id>.json`
    //    so `one_at_a_time` never wedges!
    let bad_meas = json!({
        "v": 1,
        "id": "m_bad",
        "verb": "measure",
        "question": q1,
        "kind": "candidate",
        "blind_spot": "nonexistent_spot",
    });
    fs::write(
        leg_clone.join("outbox").join("m_bad.json"),
        serde_json::to_vec(&bad_meas).unwrap(),
    )
    .unwrap();
    let _ = sup.tick().unwrap();
    let bad_ans: Value = serde_json::from_str(
        &fs::read_to_string(leg_clone.join("inbox").join("m_bad.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(bad_ans["status"], "refused");
    assert_eq!(bad_ans["final"], true);

    // 4. `notify_verdict_on_question` closes `q1` DIRECTLY while `l1` is running, and also
    //    closes a `lift` question on `level` per `05 §2.5`!
    sup.notify_verdict_on_question(&q1, "v_acc", "accepted")
        .unwrap();
    let q1_state: String = sup
        .ledger()
        .connection()
        .query_row("SELECT state FROM question WHERE id = ?1", [&q1], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        q1_state, "closed",
        "decisive verdict must close question immediately even while leg is in grace window"
    );

    let q_lift = admit_owner_question(
        sup.ledger_mut(),
        "lift",
        "Lift test",
        Some("lift_pool"),
        None,
        "open",
        None,
    )
    .unwrap()
    .unwrap();
    sup.notify_verdict_on_question(&q_lift, "v_lvl", "level")
        .unwrap();
    let q_lift_state: String = sup
        .ledger()
        .connection()
        .query_row("SELECT state FROM question WHERE id = ?1", [&q_lift], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        q_lift_state, "closed",
        "lift question must close on 'level' verdict per 05 §2.5"
    );

    // 5. `STOP` file + `control/outbox` `Stop` request: Step 0 answers `control/inbox/<id>.json`
    //    AND `execute_stop` is idempotent (only 1 `supervisor.stopped` event!).
    write_stop_file(&home_dir).unwrap();
    let ctrl_req = ControlRequest {
        v: 1,
        id: "stop_req_1".to_string(),
        command: OwnerCommand::Stop,
        expires_at: None,
    };
    fs::write(
        home_dir
            .join("control")
            .join("outbox")
            .join("stop_req_1.json"),
        serde_json::to_vec(&ctrl_req).unwrap(),
    )
    .unwrap();
    let r_stop = sup.tick().unwrap();
    assert!(r_stop.stopped);
    let stop_resp: ControlResponse = serde_json::from_str(
        &fs::read_to_string(
            home_dir
                .join("control")
                .join("inbox")
                .join("stop_req_1.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        stop_resp.ok,
        "Step 0 must answer control/outbox Stop request"
    );

    // Calling execute_stop again must be idempotent (no duplicate supervisor.stopped!).
    assert!(sup.execute_stop().unwrap());
    let stop_events = sup
        .ledger()
        .all_events()
        .unwrap()
        .into_iter()
        .filter(|e| e.event_type == "supervisor.stopped")
        .count();
    assert_eq!(stop_events, 1, "execute_stop must be idempotent");

    // 6. Persist Closed provider state + held_kinds + waiting leg across supervisor restart!
    let until_ts = t0 + Duration::hours(6);
    sup.ledger_mut()
        .append(
            "provider.changed",
            "runner",
            json!({
                "provider": "codex",
                "state": "closed",
                "until": until_ts.to_rfc3339(),
                "reason": "THROTTLE",
                "session_limit": 1,
                "throttle_streak": 2,
                "held_kinds": ["build"],
            }),
        )
        .unwrap();
    // Create a parked (`waiting`) leg in SQLite on a fresh open question `q_wait`.
    let q_wait = admit_owner_question(
        sup.ledger_mut(),
        "build",
        "Parked question",
        Some("park_pool"),
        None,
        "private",
        None,
    )
    .unwrap()
    .unwrap();
    let b_hash = sup.ledger().store_blob(b"wait brief").unwrap();
    sup.ledger_mut()
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_wait_1",
                "question": q_wait,
                "family": "gpt",
                "provider": "codex",
                "model": "gpt-5",
                "tool_version": "1.0.0",
                "base": base_id,
                "commit": base_commit,
                "brief": b_hash,
                "rule": 5,
            }),
        )
        .unwrap();
    sup.ledger_mut()
        .append(
            "leg.changed",
            "runner",
            json!({
                "id": "l_wait_1",
                "state": "waiting",
                "waiting_for": ["s99"],
            }),
        )
        .unwrap();
    // Also create a running leg on ALREADY-CLOSED `q1` with NO `pid.json` to verify
    // `reconcile_previous_legs` does NOT resurrect `q1`!
    sup.ledger_mut()
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l_orphan_closed",
                "question": q1,
                "family": "gpt",
                "provider": "codex",
                "model": "gpt-5",
                "tool_version": "1.0.0",
                "base": base_id,
                "commit": base_commit,
                "brief": b_hash,
                "rule": 5,
            }),
        )
        .unwrap();

    drop(sup);
    let _ = fs::remove_file(home_dir.join("STOP"));

    let (codex_adapter2, _) = DummyAdapter::new(ProviderKind::Codex, clock.clone());
    let reg2 = ProviderRegistration::new(
        ProviderKind::Codex,
        "gpt-5",
        vec!["week".to_string()],
        2,
        Box::new(codex_adapter2),
    );
    let sup2 = Supervisor::start_multi(
        cfg,
        vec![reg2],
        clock,
        host_clock,
        net,
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .unwrap();

    // Verify `codex` restored Closed `until`, `held_kinds`, and `throttle_streak`.
    let rt = sup2.pacer().provider("codex").unwrap();
    assert_eq!(
        rt.state,
        ProviderState::Closed {
            until: until_ts,
            reason: CloseReason::Throttle
        }
    );
    assert_eq!(rt.throttle_streak, 2);
    assert!(rt.held_kinds.contains("build"));

    // Verify `waiting` leg was hydrated!
    assert!(
        sup2.active_legs()
            .get("l_wait_1")
            .is_some_and(|l| l.state == LegStateKind::Waiting),
        "waiting legs must be hydrated on restart"
    );

    // Verify closed `q1` was NOT resurrected by `reconcile_previous_legs`!
    let q1_after: String = sup2
        .ledger()
        .connection()
        .query_row("SELECT state FROM question WHERE id = ?1", [&q1], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        q1_after, "closed",
        "reconcile_previous_legs must never resurrect closed questions"
    );
}

fn channel_home(tmp: &Path) -> PathBuf {
    let home_dir = tmp.join("home");
    let pack_dir = tmp.join("pack");
    let repo_dir = tmp.join("source.git");
    let seed_tree = tmp.join("seed_tree");
    copy_dir_recursive(&toy_pack_source_dir(), &pack_dir);
    fs::create_dir_all(seed_tree.join("solver")).unwrap();
    fs::write(seed_tree.join("solver/toy.toml"), "base = 100.0\n").unwrap();
    seed_bare_repo_from_tree(&repo_dir, &seed_tree, "initial base").unwrap();
    drop(BenchService::open(&home_dir, &pack_dir, &repo_dir).unwrap());
    home_dir
}

/// A supervisor on the home of [`channel_home`], with its own clock.
fn channel_supervisor(tmp: &Path, now: chrono::DateTime<Utc>) -> Supervisor<MemoryAlertSink> {
    let clock = Arc::new(TestClock::new(now));
    let (adapter, _) = DummyAdapter::new(ProviderKind::Codex, clock.clone());
    let mut cfg = SupervisorConfig::new(
        tmp.join("home"),
        tmp.join("work"),
        tmp.join("pack"),
        tmp.join("source.git"),
        tmp.join("eval"),
    );
    cfg.provider_name = "codex".to_string();
    Supervisor::start_multi(
        cfg,
        vec![ProviderRegistration::new(
            ProviderKind::Codex,
            "gpt-5",
            vec!["week".to_string()],
            1,
            Box::new(adapter),
        )],
        clock.clone(),
        Arc::new(TestHostClockBridge::new(clock)),
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .unwrap()
}

/// 01 §4.2: an owner's decision reaches a running supervisor through `control/outbox/`, a refusal
/// is an answer that the supervisor survives, and an unanswered decision is taken back.
#[test]
fn owner_decisions_travel_through_the_control_channel_and_are_never_applied_late() {
    let tmp = TempDir::new().unwrap();
    let home_dir = channel_home(tmp.path());

    let decide = |decision: OwnerDecision, wait: u64| {
        send_owner_command(
            &home_dir,
            OwnerCommand::Decide { decision },
            Utc::now(),
            StdDuration::from_millis(wait),
        )
    };
    let fleet = || {
        let ledger = Ledger::open_read_only(&home_dir).unwrap();
        hx_core::load_fleet_config(&ledger).unwrap().max_total_legs
    };

    // Nobody runs: applied at once, under the lock.
    assert!(
        decide(OwnerDecision::FleetMaxLegs { max: 5 }, 0)
            .unwrap()
            .ok
    );
    assert_eq!(fleet(), 5);

    // Someone holds the lock and does not answer: the request does not stay behind.
    let lock = SupervisorLock::acquire(&home_dir).unwrap();
    let err = decide(OwnerDecision::FleetMaxLegs { max: 9 }, 60).unwrap_err();
    assert!(err.to_string().contains("withdrawn"), "{err}");
    let outbox = home_dir.join("control").join("outbox");
    assert_eq!(fs::read_dir(&outbox).unwrap().count(), 0);
    drop(lock);

    let mut sup = channel_supervisor(tmp.path(), Utc::now());
    sup.tick().unwrap();
    assert_eq!(fleet(), 5, "a withdrawn decision must not be applied later");

    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        let owner = s.spawn(|| {
            let refused = decide(
                OwnerDecision::AcceptProposal {
                    id: "pr99".to_string(),
                },
                10_000,
            );
            let applied = decide(OwnerDecision::FleetMaxLegs { max: 7 }, 10_000);
            done.store(true, Ordering::Relaxed);
            (refused, applied)
        });
        while !done.load(Ordering::Relaxed) {
            sup.tick().unwrap();
            std::thread::sleep(StdDuration::from_millis(5));
        }
        let (refused, applied) = owner.join().unwrap();
        let refused = refused.unwrap();
        assert!(
            !refused.ok && refused.message.contains("pr99"),
            "{refused:?}"
        );
        assert!(applied.unwrap().ok);
    });
    assert_eq!(fleet(), 7);
    assert!(sup.ledger().verify().is_ok());
}

/// 01 §4.2: what is found in `control/outbox/` is applied once or answered in words, whatever the
/// supervisor's own clock says.
#[test]
fn late_left_over_and_unreadable_requests_are_answered_and_not_applied() {
    let tmp = TempDir::new().unwrap();
    let home_dir = channel_home(tmp.path());
    let outbox = home_dir.join("control").join("outbox");
    fs::create_dir_all(&outbox).unwrap();
    let fleet = |max: u32| {
        format!(
            r#""command":{{"cmd":"decide","decision":{{"decision":"fleet_max_legs","max":{max}}}}}"#
        )
    };
    let put = |file: &str, text: String| fs::write(outbox.join(file), text).unwrap();
    let request = |id: &str, max: u32, expires: Option<chrono::DateTime<Utc>>| {
        let end = expires.map_or(String::new(), |t| {
            format!(r#","expires_at":"{}""#, t.to_rfc3339())
        });
        format!(r#"{{"v":1,"id":"{id}",{}{end}}}"#, fleet(max))
    };
    let answer = |id: &str| -> ControlResponse {
        let path = home_dir.join("control/inbox").join(format!("{id}.json"));
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    };
    let max_legs = |sup: &Supervisor<MemoryAlertSink>| {
        hx_core::load_fleet_config(sup.ledger())
            .unwrap()
            .max_total_legs
    };

    put("left.taken", request("left", 11, None));
    put(
        "late.json",
        request("late", 12, Some(Utc::now() - Duration::seconds(1))),
    );
    put("bad.json", "{\"v\":1".to_string());
    // Its own clock is years behind the host's.
    let long_ago = Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap();
    let mut sup = channel_supervisor(tmp.path(), long_ago);
    let untouched = max_legs(&sup);
    assert!(untouched != 11 && untouched != 12);
    for (id, words) in [
        ("left", "its result is not known"),
        ("late", "too long ago"),
        ("bad", "could not be read"),
    ] {
        let told = answer(id);
        assert!(!told.ok && told.message.contains(words), "{told:?}");
    }
    assert_eq!(fs::read_dir(&outbox).unwrap().count(), 0);

    // In time, and a file written before requests carried an expiry.
    put(
        "soon.json",
        request("soon", 13, Some(Utc::now() + Duration::seconds(60))),
    );
    sup.tick().unwrap();
    assert!(answer("soon").ok);
    assert_eq!(max_legs(&sup), 13);
    put("old.json", request("old", 14, None));
    sup.tick().unwrap();
    assert!(answer("old").ok);
    assert_eq!(max_legs(&sup), 14);
    assert_eq!(fs::read_dir(&outbox).unwrap().count(), 0);

    // A left-over is not applied either when STOP keeps the supervisor idle.
    drop(sup);
    write_stop_file(&home_dir).unwrap();
    put("held.taken", request("held", 15, None));
    let sup = channel_supervisor(tmp.path(), long_ago);
    assert!(!answer("held").ok);
    assert_eq!(max_legs(&sup), 14);
    assert_eq!(fs::read_dir(&outbox).unwrap().count(), 0);
}

/// Spec 13 sets no upper limit: what the owner asks for is what is recorded.
#[test]
fn the_fleet_size_is_recorded_as_asked() {
    let tmp = TempDir::new().unwrap();
    let ask = |max: u32| {
        send_owner_command(
            tmp.path(),
            OwnerCommand::Decide {
                decision: OwnerDecision::FleetMaxLegs { max },
            },
            Utc::now(),
            StdDuration::ZERO,
        )
        .unwrap()
    };
    let recorded = || {
        let ledger = Ledger::open_read_only(tmp.path()).unwrap();
        hx_core::load_fleet_config(&ledger).unwrap().max_total_legs
    };
    let more = MOST_LEGS + 4;
    let answer = ask(more);
    assert!(answer.ok && answer.message.contains("20"), "{answer:?}");
    assert_eq!(recorded(), more);
    assert!(!ask(0).ok);
    assert_eq!(recorded(), more);
}
