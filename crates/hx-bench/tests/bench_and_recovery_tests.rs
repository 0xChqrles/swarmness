//! Integration tests for `BenchService` (M0-05, M0-07, M0-T05, M0-T06, M0-T07).

use chrono::Duration as ChronoDuration;
use hx_bench::bench::{BenchService, MeasureRequest, ReconcileAction};
use hx_bench::common::{
    remove_tree_force, BenchError, BuildUse, JobState, RefusalReason, VoidReason,
};
use hx_bench::eval_agent::{EvalAgent, EvalJobStatus};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn write_executable(path: &Path, script: &str) {
    fs::write(path, script).expect("write script");
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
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
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Create a self-contained test pack following `03-pack-interface.md` and `packs/toy/README.md`.
fn create_test_pack(pack_dir: &Path, check_needs: &str) {
    fs::create_dir_all(pack_dir).unwrap();
    let pack_toml = format!(
        r#"
editable = ["solver/**"]

[pack]
name = "toy-bench-test"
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
needs = "{check_needs}"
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
start_temp_max_c = 45
gate_timeout_s = 30
clock = "virtual"

[verdict]
smallest_gain = 0.3
planned_job_error = 0.25

[[blind_spot]]
id = "toy_blind"
text = "Blind spot for test"

[export]
allow = ["solver/**"]

[judge]
kind = "program"
"#
    );
    fs::write(pack_dir.join("pack.toml"), pack_toml).unwrap();
    fs::write(pack_dir.join("CONTRACT.md"), "test contract\n").unwrap();
    fs::write(pack_dir.join("RULES.md"), "test rules\n").unwrap();

    // ./build <src> <out> [--off <switch>]
    let build_script = r#"#!/usr/bin/env python3
import hashlib, json, os, sys

src_dir = sys.argv[1]
out_dir = sys.argv[2]
offs = []
i = 3
while i < len(sys.argv):
    if sys.argv[i] == "--off" and i + 1 < len(sys.argv):
        offs.append(sys.argv[i + 1])
        i += 2
    else:
        i += 1

cfg_path = os.path.join(src_dir, "solver", "config.json")
with open(cfg_path, "r") as f:
    cfg = json.load(f)

if cfg.get("fail_build", False):
    print(json.dumps({"v": 1, "ok": False, "error": "forced build failure"}))
    sys.exit(1)

# Apply --off switches: if switch is disabled, revert to base config
active_switch = cfg.get("switch")
if active_switch and active_switch in offs:
    cfg = {
        "gain": 0.0,
        "wrong_output": -1,
        "wrong_all": False,
        "expected_path": "base",
        "path": "base",
        "sleep_s": 0.0,
    }

# Produce 1024 outputs
outputs = []
wrong_idx = int(cfg.get("wrong_output", -1))
wrong_all = bool(cfg.get("wrong_all", False))
for idx in range(1024):
    val = hashlib.sha256(f"toy:{idx}".encode()).hexdigest()[:8]
    if wrong_all or idx == wrong_idx:
        val = "deadbeef"
    outputs.append(val)

os.makedirs(out_dir, exist_ok=True)
with open(os.path.join(out_dir, "artifact.json"), "w") as f:
    json.dump(cfg, f, sort_keys=True)
with open(os.path.join(out_dir, "outputs.txt"), "w") as f:
    f.write("\n".join(outputs) + "\n")

expected_path = cfg.get("expected_path", "base")
print(json.dumps({
    "v": 1,
    "ok": True,
    "toolchain": "mock-py-1",
    "flags": "release",
    "switches": [active_switch] if active_switch else [],
    "expected_path": expected_path,
    "files": ["artifact.json", "outputs.txt"],
}))
"#;
    write_executable(&pack_dir.join("build"), build_script);

    // ./check <artifact-dir> [--force <switch>] [--equals <base-artifact-dir>]
    let check_script = r#"#!/usr/bin/env python3
import hashlib, json, os, sys

art_dir = sys.argv[1]
equals_dir = None
i = 2
while i < len(sys.argv):
    if sys.argv[i] == "--equals" and i + 1 < len(sys.argv):
        equals_dir = sys.argv[i + 1]
        i += 2
    elif sys.argv[i] == "--force" and i + 1 < len(sys.argv):
        i += 2
    else:
        i += 1

with open(os.path.join(art_dir, "outputs.txt"), "r") as f:
    got = [line.strip() for line in f if line.strip()]

if equals_dir is not None:
    with open(os.path.join(equals_dir, "outputs.txt"), "r") as f:
        base_out = [line.strip() for line in f if line.strip()]
    exact = (got == base_out)
    first_diff = None
    if not exact:
        for idx, (a, b) in enumerate(zip(got, base_out)):
            if a != b:
                first_diff = idx
                break
    print(json.dumps({"v": 1, "exact": exact, "checked": len(got), "first_difference": first_diff, "path": "base"}))
    sys.exit(0 if exact else 1)

first_diff = None
for idx in range(1024):
    exp = hashlib.sha256(f"toy:{idx}".encode()).hexdigest()[:8]
    if idx >= len(got) or got[idx] != exp:
        first_diff = idx
        break

exact = first_diff is None
with open(os.path.join(art_dir, "artifact.json"), "r") as f:
    cfg = json.load(f)
print(json.dumps({
    "v": 1,
    "exact": exact,
    "checked": 1024,
    "first_difference": first_diff,
    "path": cfg.get("path", "base"),
}))
sys.exit(0 if exact else 1)
"#;
    write_executable(&pack_dir.join("check"), check_script);

    // ./run <artifact-dir> | --device
    let run_script = r#"#!/usr/bin/env python3
import hashlib, json, os, sys, time

if len(sys.argv) >= 2 and sys.argv[1] == "--device":
    print(json.dumps({"v": 1, "state": "free", "temp_c": 40.0, "processes": []}))
    sys.exit(0)

art_dir = sys.argv[1]
arm_name = os.path.basename(os.path.normpath(art_dir))
with open(os.path.join(art_dir, "artifact.json"), "r") as f:
    cfg = json.load(f)

sleep_s = float(cfg.get("sleep_s", 0.0))
if sleep_s > 0:
    time.sleep(sleep_s)

job_id = os.environ["HX_JOB_ID"]
trial_idx = int(os.environ["HX_TRIAL_INDEX"])
start_age = float(os.environ["HX_START_AGE_S"])

h = hashlib.sha256(f"{job_id}|{arm_name}|{trial_idx}".encode()).digest()
noise = ((int.from_bytes(h[:4], "big") / (2**32)) - 0.5) * 0.2
score = round(1500.0 + float(cfg.get("gain", 0.0)) + noise, 6)
wrong_all = bool(cfg.get("wrong_all", False))
ok = not wrong_all

print(json.dumps({
    "v": 1,
    "ok": ok,
    "score": score,
    "process_age_s": start_age,
    "setup_s": 1.0,
    "path": cfg.get("path", "base"),
    "start_temp_c": 40.0,
}))
sys.exit(0 if ok else 1)
"#;
    write_executable(&pack_dir.join("run"), run_script);

    write_executable(
        &pack_dir.join("official"),
        "#!/bin/sh\necho '{\"v\":1,\"none\":true}'\n",
    );
}

fn init_git_repo(repo_dir: &Path) -> String {
    fs::create_dir_all(repo_dir.join("solver")).unwrap();
    git(repo_dir, &["init"]);
    fs::write(
        repo_dir.join("solver/config.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "gain": 0.0,
            "wrong_output": -1,
            "wrong_all": false,
            "expected_path": "base",
            "path": "base",
            "sleep_s": 0.0,
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(repo_dir.join("README.txt"), "protected file\n").unwrap();
    git(repo_dir, &["add", "."]);
    git(repo_dir, &["commit", "-m", "base commit"]);
    git(repo_dir, &["rev-parse", "HEAD"])
}

fn commit_solver_config(repo_dir: &Path, base: &str, cfg: serde_json::Value, msg: &str) -> String {
    git(repo_dir, &["checkout", "--quiet", base]);
    fs::write(
        repo_dir.join("solver/config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    git(repo_dir, &["add", "solver/config.json"]);
    git(repo_dir, &["commit", "-m", msg]);
    git(repo_dir, &["rev-parse", "HEAD"])
}

fn base_req(
    commit: &str,
    base_commit: &str,
    base_artifact: &str,
    use_kind: BuildUse,
    priority: u8,
) -> MeasureRequest {
    MeasureRequest {
        commit_hash: commit.to_string(),
        base_commit: base_commit.to_string(),
        base_artifact: base_artifact.to_string(),
        base_expected_path: Some("base".to_string()),
        use_kind,
        priority,
        evaluator_id: "eval-1".to_string(),
        switch: None,
        force_check: false,
        removes: if use_kind == BuildUse::Ceiling {
            Some("pool-alpha".to_string())
        } else {
            None
        },
        blind_spot: None,
        trace_counter: None,
        question: None,
        leg: None,
        device_file: None,
        foreign_pid_file: None,
        poll_interval_ms: 20,
    }
}

#[test]
fn m0_t05_exactness_gate_and_permanent_never_exact_ceiling_mark() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let pack = tmp.path().join("pack");
    let repo = tmp.path().join("repo");

    create_test_pack(&pack, "none");
    let base_commit = init_git_repo(&repo);
    let eval_agent = EvalAgent::new(&eval_root, "eval-1").unwrap();
    let mut bench = BenchService::open(&home, &pack, &repo).unwrap();
    let base_art = bench.prepare_base(&base_commit, &eval_agent).unwrap();

    // 1. Wrong at first (0), middle (511), and last (1023) outputs -> all refused with exactness, 0 trials.
    for (label, idx) in [("first", 0), ("middle", 511), ("last", 1023)] {
        let c = commit_solver_config(
            &repo,
            &base_commit,
            serde_json::json!({"gain": 1.0, "wrong_output": idx, "expected_path": "fast", "path": "fast"}),
            &format!("wrong {label}"),
        );
        let j = bench
            .submit_measure(base_req(
                &c,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ))
            .unwrap();
        let after = bench.build_and_check_job(&j.id, &eval_agent).unwrap();
        assert_eq!(
            after.state,
            JobState::Refused,
            "wrong-{label} must be refused"
        );
        assert_eq!(after.refusal, Some(RefusalReason::Exactness));
        assert!(bench.trials_for_job(&j.id).is_empty());
    }

    // 2. Build failure -> refused with build.
    let c_fail = commit_solver_config(
        &repo,
        &base_commit,
        serde_json::json!({"fail_build": true}),
        "fail build",
    );
    let j_fail = bench
        .submit_measure(base_req(
            &c_fail,
            &base_commit,
            &base_art.hash,
            BuildUse::Candidate,
            5,
        ))
        .unwrap();
    let after_fail = bench.build_and_check_job(&j_fail.id, &eval_agent).unwrap();
    assert_eq!(after_fail.state, JobState::Refused);
    assert_eq!(after_fail.refusal, Some(RefusalReason::Build));

    // 3. Ceiling arm -> allowed to time even though outputs are wrong; marks commit & artifact forever!
    let c_ceil = commit_solver_config(
        &repo,
        &base_commit,
        serde_json::json!({"gain": 3.1, "wrong_all": true, "expected_path": "fast", "path": "fast"}),
        "ceiling arm",
    );
    let j_ceil = bench
        .submit_measure(base_req(
            &c_ceil,
            &base_commit,
            &base_art.hash,
            BuildUse::Ceiling,
            4,
        ))
        .unwrap();
    let ready_ceil = bench.build_and_check_job(&j_ceil.id, &eval_agent).unwrap();
    assert_eq!(ready_ceil.state, JobState::Ready);
    let done_ceil = bench.run_ready_job_sync(&j_ceil.id, &eval_agent).unwrap();
    assert_eq!(done_ceil.state, JobState::Done);
    assert_eq!(bench.trials_for_job(&j_ceil.id).len(), 13);

    let ceil_artifact = bench.state().series[&j_ceil.series]
        .artifact
        .clone()
        .unwrap();
    assert!(bench.state().never_exact_commits.contains(&c_ceil));
    assert!(bench.state().never_exact_artifacts.contains(&ceil_artifact));

    // 4. Attempting to reuse the ceiling commit as Candidate, Stack, or Release is ALWAYS refused!
    for use_kind in [BuildUse::Candidate, BuildUse::Stack, BuildUse::Release] {
        let refused = bench
            .submit_measure(base_req(&c_ceil, &base_commit, &base_art.hash, use_kind, 5))
            .unwrap();
        assert_eq!(refused.state, JobState::Refused);
        assert_eq!(refused.refusal, Some(RefusalReason::MarkedCeiling));
    }

    // 5. Even a brand-new commit producing the exact same binary hash is refused as MarkedCeiling!
    let c_ceil_clone = commit_solver_config(
        &repo,
        &base_commit,
        serde_json::json!({"gain": 3.1, "wrong_all": true, "expected_path": "fast", "path": "fast"}),
        "different commit same ceiling bytes",
    );
    assert_ne!(c_ceil_clone, c_ceil);
    let j_clone = bench
        .submit_measure(base_req(
            &c_ceil_clone,
            &base_commit,
            &base_art.hash,
            BuildUse::Candidate,
            5,
        ))
        .unwrap();
    let after_clone = bench.build_and_check_job(&j_clone.id, &eval_agent).unwrap();
    assert_eq!(after_clone.state, JobState::Refused);
    assert_eq!(after_clone.refusal, Some(RefusalReason::MarkedCeiling));

    // 6. Release / hx chance guard refuses both commit and artifact hash.
    assert_eq!(
        bench.check_not_marked_ceiling(Some(&c_ceil), None),
        Err(RefusalReason::MarkedCeiling)
    );
    assert_eq!(
        bench.check_not_marked_ceiling(None, Some(&ceil_artifact)),
        Err(RefusalReason::MarkedCeiling)
    );

    remove_tree_force(&home).unwrap();
    remove_tree_force(&eval_root).unwrap();
}

#[test]
fn m0_t06_editable_path_refusal_and_pinned_binary_survives_source_deletion() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let pack = tmp.path().join("pack");
    let repo = tmp.path().join("repo");

    create_test_pack(&pack, "none");
    let base_commit = init_git_repo(&repo);
    let eval_agent = EvalAgent::new(&eval_root, "eval-1").unwrap();
    let mut bench = BenchService::open(&home, &pack, &repo).unwrap();
    let base_art = bench.prepare_base(&base_commit, &eval_agent).unwrap();

    // 1. Commit touching a path outside `editable` (`README.txt`) -> refused BEFORE queueing!
    git(&repo, &["checkout", "--quiet", &base_commit]);
    fs::write(repo.join("README.txt"), "illegal edit\n").unwrap();
    git(&repo, &["add", "README.txt"]);
    git(&repo, &["commit", "-m", "outside editable"]);
    let c_outside = git(&repo, &["rev-parse", "HEAD"]);

    let j_outside = bench
        .submit_measure(base_req(
            &c_outside,
            &base_commit,
            &base_art.hash,
            BuildUse::Candidate,
            5,
        ))
        .unwrap();
    assert_eq!(j_outside.state, JobState::Refused);
    assert_eq!(j_outside.refusal, Some(RefusalReason::Path));
    assert!(j_outside.detail.as_deref().unwrap().contains("README.txt"));

    // 2. Valid commit -> build, pin, and hold in Ready state.
    let c_good = commit_solver_config(
        &repo,
        &base_commit,
        serde_json::json!({"gain": 0.5, "expected_path": "fast", "path": "fast"}),
        "good candidate",
    );
    let j_good = bench
        .submit_measure(base_req(
            &c_good,
            &base_commit,
            &base_art.hash,
            BuildUse::Candidate,
            5,
        ))
        .unwrap();
    let ready = bench.build_and_check_job(&j_good.id, &eval_agent).unwrap();
    assert_eq!(ready.state, JobState::Ready);
    let pinned_hash = bench.state().series[&j_good.series]
        .artifact
        .clone()
        .unwrap();

    // 3. Delete the ENTIRE git source repository before releasing the queue!
    remove_tree_force(&repo).unwrap();
    assert!(!repo.exists());

    // 4. Release the queue: pinned copy runs and completes with the recorded artifact hash!
    let done = bench.run_ready_job_sync(&j_good.id, &eval_agent).unwrap();
    assert_eq!(done.state, JobState::Done);
    let trials = bench.trials_for_job(&j_good.id);
    assert_eq!(trials.len(), 13);
    assert!(trials
        .iter()
        .filter(|t| t.arm == "c")
        .all(|t| t.artifact == pinned_hash));

    remove_tree_force(&home).unwrap();
    remove_tree_force(&eval_root).unwrap();
}

#[test]
fn priority_queue_ageing_and_state_machine_enforcement() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let pack = tmp.path().join("pack");
    let repo = tmp.path().join("repo");

    create_test_pack(&pack, "none");
    let base_commit = init_git_repo(&repo);
    let eval_agent = EvalAgent::new(&eval_root, "eval-1").unwrap();
    let mut bench = BenchService::open(&home, &pack, &repo).unwrap();
    let base_art = bench.prepare_base(&base_commit, &eval_agent).unwrap();

    let c1 = commit_solver_config(
        &repo,
        &base_commit,
        serde_json::json!({"gain": 0.1, "expected_path": "fast", "path": "fast"}),
        "cand 1",
    );
    let c2 = commit_solver_config(
        &repo,
        &base_commit,
        serde_json::json!({"gain": 0.2, "expected_path": "fast", "path": "fast"}),
        "cand 2",
    );
    let c3 = commit_solver_config(
        &repo,
        &base_commit,
        serde_json::json!({"gain": 0.3, "expected_path": "fast", "path": "fast"}),
        "cand 3",
    );

    let j_p5 = bench
        .submit_measure(base_req(
            &c1,
            &base_commit,
            &base_art.hash,
            BuildUse::Candidate,
            5,
        ))
        .unwrap();
    let j_p3 = bench
        .submit_measure(base_req(
            &c2,
            &base_commit,
            &base_art.hash,
            BuildUse::Candidate,
            3,
        ))
        .unwrap();
    let j_p6 = bench
        .submit_measure(base_req(
            &c3,
            &base_commit,
            &base_art.hash,
            BuildUse::Candidate,
            6,
        ))
        .unwrap();

    // Illegal transition Queued -> Running must fail.
    let err = bench
        .transition_job(&j_p5.id, JobState::Running)
        .unwrap_err();
    assert!(matches!(err, BenchError::InvalidTransition { .. }));

    bench.build_and_check_job(&j_p5.id, &eval_agent).unwrap();
    bench.build_and_check_job(&j_p3.id, &eval_agent).unwrap();
    bench.build_and_check_job(&j_p6.id, &eval_agent).unwrap();

    let now = bench.state().jobs[&j_p6.id].created_at;
    // Initially level 3 beats level 5 and level 6.
    assert_eq!(bench.next_ready_job(now).unwrap().id, j_p3.id);

    // Ageing: +1 level per whole hour waited; level 6 never ages.
    let rec_p5 = &bench.state().jobs[&j_p5.id];
    let rec_p6 = &bench.state().jobs[&j_p6.id];
    assert_eq!(BenchService::effective_priority(rec_p5, now), 5);
    assert_eq!(
        BenchService::effective_priority(rec_p5, now + ChronoDuration::hours(3)),
        2
    );
    assert_eq!(
        BenchService::effective_priority(rec_p5, now + ChronoDuration::hours(10)),
        1
    );
    assert_eq!(
        BenchService::effective_priority(rec_p6, now + ChronoDuration::hours(10)),
        6
    );

    // After 3 hours, j_p5 (effective 2) vs j_p3 (effective 1) -> j_p3 still wins;
    // after 5 hours, both hit floor 1 and j_p5 wins FIFO because it was created first!
    assert_eq!(
        bench
            .next_ready_job(now + ChronoDuration::hours(5))
            .unwrap()
            .id,
        j_p5.id
    );

    remove_tree_force(&home).unwrap();
    remove_tree_force(&eval_root).unwrap();
}

#[test]
fn m0_t07_crash_recovery_running_finished_absent_building_and_failed_partway() {
    let tmp = tempfile::tempdir().unwrap();
    let home_ref = tmp.path().join("home_ref");
    let eval_ref = tmp.path().join("eval_ref");
    let pack = tmp.path().join("pack");
    let repo = tmp.path().join("repo");

    create_test_pack(&pack, "none");
    let base_commit = init_git_repo(&repo);
    let c_slow = commit_solver_config(
        &repo,
        &base_commit,
        serde_json::json!({"gain": 0.4, "sleep_s": 0.06, "expected_path": "fast", "path": "fast"}),
        "slow candidate",
    );

    // 0. Undisturbed baseline run under job id `j1` to get reference deterministic scores.
    let eval_agent_ref = EvalAgent::new(&eval_ref, "eval-1").unwrap();
    let mut bench_ref = BenchService::open(&home_ref, &pack, &repo).unwrap();
    let base_art_ref = bench_ref
        .prepare_base(&base_commit, &eval_agent_ref)
        .unwrap();
    let j_ref = bench_ref
        .submit_measure(base_req(
            &c_slow,
            &base_commit,
            &base_art_ref.hash,
            BuildUse::Candidate,
            5,
        ))
        .unwrap();
    assert_eq!(j_ref.id, "j1");
    bench_ref
        .build_and_check_job("j1", &eval_agent_ref)
        .unwrap();
    bench_ref.run_ready_job_sync("j1", &eval_agent_ref).unwrap();
    let expected_scores: Vec<f64> = bench_ref
        .verdict_eligible_trials(&j_ref.series)
        .iter()
        .map(|t| t.score.unwrap())
        .collect();
    assert_eq!(expected_scores.len(), 12);

    // 1. Case A: Supervisor crashes while job is STILL RUNNING on detached `hx-eval` -> Adopted!
    let home_a = tmp.path().join("home_a");
    let eval_a = tmp.path().join("eval_a");
    let eval_agent_a = EvalAgent::new(&eval_a, "eval-1")
        .unwrap()
        .with_eval_binary(env!("CARGO_BIN_EXE_hx-eval"));
    let series_a = {
        let mut bench = BenchService::open(&home_a, &pack, &repo).unwrap();
        let base_art = bench.prepare_base(&base_commit, &eval_agent_a).unwrap();
        let j = bench
            .submit_measure(base_req(
                &c_slow,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ))
            .unwrap();
        bench.build_and_check_job(&j.id, &eval_agent_a).unwrap();
        bench
            .dispatch_ready_job_detached(&j.id, &eval_agent_a)
            .unwrap();
        // Verify build/check proceeds outside lock while job is running on evaluator!
        let c_other = commit_solver_config(
            &repo,
            &base_commit,
            serde_json::json!({"gain": 0.2, "expected_path": "fast", "path": "fast"}),
            "parallel build",
        );
        let j2 = bench
            .submit_measure(base_req(
                &c_other,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ))
            .unwrap();
        let j2_ready = bench.build_and_check_job(&j2.id, &eval_agent_a).unwrap();
        assert_eq!(j2_ready.state, JobState::Ready);
        j.series
        // Drop `bench` immediately (simulating kill -9 while detached hx-eval keeps running).
    };

    // Reopen bench and reconcile while `j1` is still running!
    let mut bench_a = BenchService::open(&home_a, &pack, &repo).unwrap();
    let rec_a = bench_a.reconcile(&eval_agent_a).unwrap();
    assert!(
        matches!(
            rec_a.actions.get("j1"),
            Some(ReconcileAction::Adopted | ReconcileAction::Collected)
        ),
        "expected Adopted or Collected, got {:?}",
        rec_a.actions
    );
    if rec_a.actions.get("j1") == Some(&ReconcileAction::Adopted) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if eval_agent_a.status("j1").unwrap().status == EvalJobStatus::Finished {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(25));
        }
        bench_a.collect_finished_job("j1", &eval_agent_a).unwrap();
    }
    assert_eq!(bench_a.state().jobs["j1"].state, JobState::Done);
    let scores_a: Vec<f64> = bench_a
        .verdict_eligible_trials(&series_a)
        .iter()
        .map(|t| t.score.unwrap())
        .collect();
    assert_eq!(scores_a, expected_scores);

    // 2. Case B: Supervisor crashes and restarts AFTER evaluator finished -> Collected!
    let home_b = tmp.path().join("home_b");
    let eval_b = tmp.path().join("eval_b");
    let eval_agent_b = EvalAgent::new(&eval_b, "eval-1")
        .unwrap()
        .with_eval_binary(env!("CARGO_BIN_EXE_hx-eval"));
    let series_b = {
        let mut bench = BenchService::open(&home_b, &pack, &repo).unwrap();
        let base_art = bench.prepare_base(&base_commit, &eval_agent_b).unwrap();
        let j = bench
            .submit_measure(base_req(
                &c_slow,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ))
            .unwrap();
        bench.build_and_check_job(&j.id, &eval_agent_b).unwrap();
        bench
            .dispatch_ready_job_detached(&j.id, &eval_agent_b)
            .unwrap();
        j.series
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if eval_agent_b.status("j1").unwrap().status == EvalJobStatus::Finished {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(25));
    }
    let mut bench_b = BenchService::open(&home_b, &pack, &repo).unwrap();
    let rec_b = bench_b.reconcile(&eval_agent_b).unwrap();
    assert_eq!(rec_b.actions.get("j1"), Some(&ReconcileAction::Collected));
    assert_eq!(bench_b.state().jobs["j1"].state, JobState::Done);
    let scores_b: Vec<f64> = bench_b
        .verdict_eligible_trials(&series_b)
        .iter()
        .map(|t| t.score.unwrap())
        .collect();
    assert_eq!(scores_b, expected_scores);

    // 3. Case C: Supervisor marked Running, crashed before reaching evaluator (Absent) -> Resubmitted!
    let home_c = tmp.path().join("home_c");
    let eval_c = tmp.path().join("eval_c");
    let eval_agent_c = EvalAgent::new(&eval_c, "eval-1").unwrap();
    let (series_c, orig_created_at) = {
        let mut bench = BenchService::open(&home_c, &pack, &repo).unwrap();
        let base_art = bench.prepare_base(&base_commit, &eval_agent_c).unwrap();
        let j = bench
            .submit_measure(base_req(
                &c_slow,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ))
            .unwrap();
        bench.build_and_check_job(&j.id, &eval_agent_c).unwrap();
        let created_at = bench.state().jobs["j1"].created_at;
        // Mark Running without ever sending to evaluator (simulating crash right before RPC).
        bench.transition_job("j1", JobState::Running).unwrap();
        (j.series, created_at)
    };
    let mut bench_c = BenchService::open(&home_c, &pack, &repo).unwrap();
    let rec_c = bench_c.reconcile(&eval_agent_c).unwrap();
    assert_eq!(rec_c.actions.get("j1"), Some(&ReconcileAction::Resubmitted));
    assert_eq!(bench_c.state().jobs["j1"].state, JobState::Ready);
    assert_eq!(bench_c.state().jobs["j1"].created_at, orig_created_at);
    bench_c.run_ready_job_sync("j1", &eval_agent_c).unwrap();
    let scores_c: Vec<f64> = bench_c
        .verdict_eligible_trials(&series_c)
        .iter()
        .map(|t| t.score.unwrap())
        .collect();
    assert_eq!(scores_c, expected_scores);

    // 4. Case D: Supervisor crashed during Building -> half-written build dir removed, reset to Queued!
    let home_d = tmp.path().join("home_d");
    let eval_d = tmp.path().join("eval_d");
    let eval_agent_d = EvalAgent::new(&eval_d, "eval-1").unwrap();
    {
        let mut bench = BenchService::open(&home_d, &pack, &repo).unwrap();
        let base_art = bench.prepare_base(&base_commit, &eval_agent_d).unwrap();
        let j = bench
            .submit_measure(base_req(
                &c_slow,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ))
            .unwrap();
        bench.transition_job(&j.id, JobState::Building).unwrap();
        let partial = home_d.join("build").join(&j.id);
        fs::create_dir_all(&partial).unwrap();
        fs::write(partial.join("partial.o"), b"half").unwrap();
    }
    let mut bench_d = BenchService::open(&home_d, &pack, &repo).unwrap();
    let rec_d = bench_d.reconcile(&eval_agent_d).unwrap();
    assert_eq!(
        rec_d.actions.get("j1"),
        Some(&ReconcileAction::ResetToQueued)
    );
    assert_eq!(bench_d.state().jobs["j1"].state, JobState::Queued);
    assert!(!home_d.join("build").join("j1").exists());

    // 5. Case E: Job cancelled/failed part-way -> partial trials marked interrupted and NEVER enter verdicts!
    let home_e = tmp.path().join("home_e");
    let eval_e = tmp.path().join("eval_e");
    let eval_agent_e = EvalAgent::new(&eval_e, "eval-1")
        .unwrap()
        .with_eval_binary(env!("CARGO_BIN_EXE_hx-eval"));
    let series_e = {
        let mut bench = BenchService::open(&home_e, &pack, &repo).unwrap();
        let base_art = bench.prepare_base(&base_commit, &eval_agent_e).unwrap();
        let j = bench
            .submit_measure(base_req(
                &c_slow,
                &base_commit,
                &base_art.hash,
                BuildUse::Candidate,
                5,
            ))
            .unwrap();
        bench.build_and_check_job(&j.id, &eval_agent_e).unwrap();
        bench
            .dispatch_ready_job_detached(&j.id, &eval_agent_e)
            .unwrap();
        // Let 2-3 trials run, then cancel on evaluator to simulate interrupted part-way run.
        std::thread::sleep(Duration::from_millis(200));
        eval_agent_e.cancel(&j.id).unwrap();
        j.series
    };
    let mut bench_e = BenchService::open(&home_e, &pack, &repo).unwrap();
    let rec_e = bench_e.reconcile(&eval_agent_e).unwrap();
    assert_eq!(
        rec_e.actions.get("j1"),
        Some(&ReconcileAction::FailedPartWay)
    );
    assert_eq!(bench_e.state().jobs["j1"].state, JobState::Void);
    assert_eq!(
        bench_e.state().jobs["j1"].void_reason,
        Some(VoidReason::MissingTrial)
    );
    // Partial trials are stored as interrupted, and ZERO enter verdict_eligible_trials!
    assert!(bench_e.trials_for_job("j1").iter().all(|t| t.interrupted));
    assert!(bench_e.verdict_eligible_trials(&series_e).is_empty());
    // Replacement job j2 was automatically queued in Ready state!
    assert_eq!(bench_e.state().jobs["j2"].state, JobState::Ready);

    for d in [
        home_ref, eval_ref, home_a, eval_a, home_b, eval_b, home_c, eval_c, home_d, eval_d, home_e,
        eval_e,
    ] {
        remove_tree_force(&d).unwrap();
    }
}

#[test]
fn switch_off_equals_base_and_consecutive_void_stop_alert() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let pack = tmp.path().join("pack");
    let repo = tmp.path().join("repo");

    create_test_pack(&pack, "evaluator");
    let base_commit = init_git_repo(&repo);
    let eval_agent = EvalAgent::new(&eval_root, "eval-1").unwrap();
    let mut bench = BenchService::open(&home, &pack, &repo).unwrap();
    let base_art = bench.prepare_base(&base_commit, &eval_agent).unwrap();

    // 1. Candidate behind a switch passes full check + build --off + check --equals + check --force.
    let c_sw = commit_solver_config(
        &repo,
        &base_commit,
        serde_json::json!({
            "gain": 0.4,
            "switch": "P1",
            "expected_path": "fast",
            "path": "fast"
        }),
        "switch candidate",
    );
    let mut req_sw = base_req(&c_sw, &base_commit, &base_art.hash, BuildUse::Candidate, 5);
    req_sw.switch = Some("P1".to_string());
    req_sw.force_check = true;
    let j_sw = bench.submit_measure(req_sw).unwrap();
    let ready_sw = bench.build_and_check_job(&j_sw.id, &eval_agent).unwrap();
    assert_eq!(ready_sw.state, JobState::Ready);

    // 2. Two consecutive void jobs in one series stop automatic replacement and emit alert.
    let c_fb = commit_solver_config(
        &repo,
        &base_commit,
        serde_json::json!({
            "gain": 0.0,
            "expected_path": "fast",
            "path": "base"
        }),
        "silent fallback candidate",
    );
    let j1 = bench
        .submit_measure(base_req(
            &c_fb,
            &base_commit,
            &base_art.hash,
            BuildUse::Candidate,
            5,
        ))
        .unwrap();
    bench.build_and_check_job(&j1.id, &eval_agent).unwrap();
    let j1_after = bench.run_ready_job_sync(&j1.id, &eval_agent).unwrap();
    assert_eq!(j1_after.state, JobState::Void);
    assert_eq!(j1_after.void_reason, Some(VoidReason::FallbackPath));

    // Find automatically queued replacement job in same series.
    let repl_id = bench
        .state()
        .jobs
        .values()
        .find(|j| j.series == j1.series && j.id != j1.id)
        .expect("first void should queue a replacement")
        .id
        .clone();
    let j2_after = bench.run_ready_job_sync(&repl_id, &eval_agent).unwrap();
    assert_eq!(j2_after.state, JobState::Void);

    // After 2 consecutive voids, no 3rd replacement job is created and an alert is recorded!
    let series_jobs: Vec<_> = bench
        .state()
        .jobs
        .values()
        .filter(|j| j.series == j1.series)
        .collect();
    assert_eq!(series_jobs.len(), 2);
    assert!(bench
        .state()
        .alerts
        .iter()
        .any(|a| a.contains("consecutive_voids")));

    // 3. Unknown blind_spot is refused before queueing.
    let mut req_bs = base_req(&c_sw, &base_commit, &base_art.hash, BuildUse::Candidate, 5);
    req_bs.blind_spot = Some("nonexistent_blind_spot".to_string());
    let j_bs = bench.submit_measure(req_bs).unwrap();
    assert_eq!(j_bs.state, JobState::Refused);
    assert_eq!(j_bs.refusal, Some(RefusalReason::BlindSpot));

    remove_tree_force(&home).unwrap();
    remove_tree_force(&eval_root).unwrap();
}
