//! Comprehensive end-to-end M0 acceptance tests invoking the real `hx` CLI binary,
//! `hx-eval`, `packs/toy`, `hx_core::Ledger`, `hx_bench::BenchService`, and `hx_judge`.

use hx_bench::bench::BenchService;
use hx_bench::common::remove_tree_force;
use hx_bench::eval_agent::EvalAgent;
use hx_core::{Ledger, Pack};
use hx_judge::PanelTreeInput;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn hx_bin() -> &'static str {
    env!("CARGO_BIN_EXE_hx")
}

fn toy_pack_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs/toy")
        .canonicalize()
        .expect("canonicalize packs/toy")
}

fn run_hx(args: &[&str]) -> Output {
    let hx = Path::new(hx_bin());
    // Ensure sibling `hx-eval` is discoverable via HX_EVAL_BIN if present in target/debug.
    let mut cmd = Command::new(hx);
    cmd.args(args).stdin(Stdio::null());
    if let Some(dir) = hx.parent() {
        let direct = dir.join("hx-eval");
        if direct.is_file() {
            cmd.env("HX_EVAL_BIN", direct);
        } else if let Some(parent) = dir.parent() {
            let sibling = parent.join("hx-eval");
            if sibling.is_file() {
                cmd.env("HX_EVAL_BIN", sibling);
            }
        }
    }
    cmd.output().expect("spawn hx")
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "hx-test")
        .env("GIT_AUTHOR_EMAIL", "hx-test@invalid")
        .env("GIT_COMMITTER_NAME", "hx-test")
        .env("GIT_COMMITTER_EMAIL", "hx-test@invalid")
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

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let s = entry.path();
        let d = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&s).unwrap();
        if meta.is_dir() {
            copy_dir(&s, &d);
        } else if meta.is_file() {
            if d.exists() {
                let _ = fs::remove_file(&d);
            }
            fs::copy(&s, &d).unwrap();
        }
    }
}

fn init_toy_git_repo(repo: &Path) -> String {
    let pack = toy_pack_dir();
    copy_dir(&pack.join("tree"), repo);
    git(repo, &["init"]);
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "base"]);
    git(repo, &["rev-parse", "HEAD"])
}

fn commit_toy_variant(repo: &Path, base: &str, variant: &str) -> String {
    let pack = toy_pack_dir();
    git(repo, &["checkout", "--quiet", base]);
    git(repo, &["clean", "-fdq"]);
    copy_dir(&pack.join("variants").join(variant), repo);
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "--allow-empty", "-m", variant]);
    git(repo, &["rev-parse", "HEAD"])
}

#[test]
fn hx_test_pack_toy_passes_all_9_conformance_checks() {
    let toy = toy_pack_dir();
    let out = run_hx(&["--json", "test", "pack", toy.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "hx test pack failed:\nstdout={stdout}\nstderr={stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).expect("valid JSON report");
    assert_eq!(report["passed"], true);
    let checks = report["checks"].as_array().expect("checks array");
    assert_eq!(checks.len(), 9, "expected all 9 pack conformance checks");
    let names: Vec<&str> = checks.iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        vec!["load", "repeat", "exact", "wrong", "trial", "late", "device", "read", "clean"]
    );
    for c in checks {
        assert_eq!(c["status"], "pass", "check failed: {c}");
    }
}

#[test]
fn hx_test_m0_toy_offline_tests_pass_and_real_data_tests_report_not_run() {
    let toy = toy_pack_dir();

    // Every offline/toy M0 test MUST pass with exit 0!
    for id in [
        "M0-T02", "M0-T03", "M0-T05", "M0-T06", "M0-T07", "M0-T08", "M0-T09",
    ] {
        let out = run_hx(&["test", "m0", id, "--toy-pack", toy.to_str().unwrap()]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "expected {id} to pass:\nstdout={stdout}\nstderr={stderr}"
        );
        assert!(
            stdout.contains(&format!("{id} pass")),
            "unexpected output for {id}: {stdout}"
        );
    }

    // Tests needing real card / private fixtures MUST report `not run` and exit 1 when omitted!
    for id in ["M0-T01", "M0-T04", "M0-T10", "M0-T11"] {
        let out = run_hx(&["test", "m0", id, "--toy-pack", toy.to_str().unwrap()]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(1),
            "expected {id} without real-pack/fixtures to exit 1 (not run), got stdout={stdout}"
        );
        assert!(
            stdout.contains(&format!("{id} not run")),
            "expected '{id} not run' line, got: {stdout}"
        );
    }

    // Unknown test id exits 1 (Spec 09 §2: hx test uses only 0 and 1).
    let bad = run_hx(&["test", "m0", "M0-T99"]);
    assert_eq!(bad.status.code(), Some(1));
}

#[test]
fn hx_test_m0_real_pack_and_fixtures_paths_pass_end_to_end_on_toy() {
    let toy = toy_pack_dir();

    // Exercise M0-T01, M0-T04, M0-T11 code paths end-to-end passing packs/toy as --real-pack.
    for id in ["M0-T01", "M0-T04", "M0-T11"] {
        let out = run_hx(&[
            "test",
            "m0",
            id,
            "--toy-pack",
            toy.to_str().unwrap(),
            "--real-pack",
            toy.to_str().unwrap(),
        ]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "expected {id} with --real-pack to pass:\nstdout={stdout}\nstderr={stderr}"
        );
        assert!(stdout.contains(&format!("{id} pass")), "stdout={stdout}");
    }

    // Exercise M0-T10 end-to-end with a generated synthetic fixtures directory (byte-identical pairs).
    let tmp = TempDir::new().unwrap();
    let set_dir = tmp.path().join("trials/null-set");
    fs::create_dir_all(&set_dir).unwrap();
    fs::write(
        set_dir.join("set.json"),
        serde_json::json!({
            "v": 1,
            "set": "null-set",
            "kind": "null",
            "unit": "unit",
            "synthetic": true,
            "evaluator_id": "eval-1",
            "protocol": "v1",
            "jobs": 40,
            "trials": 320
        })
        .to_string(),
    )
    .unwrap();

    let mut jobs_lines = String::new();
    let mut trial_lines = String::new();
    let art_hash = "1".repeat(64);
    for j in 0..40usize {
        let job_id = format!("j{j:03}");
        let at = format!("2027-01-10T10:{:02}:00Z", j);
        jobs_lines.push_str(&format!(
            "{}\n",
            serde_json::json!({
                "job": job_id,
                "at": at,
                "arms": [
                    {"name": "a", "role": "base", "artifact": art_hash},
                    {"name": "b", "role": "copy", "artifact": art_hash}
                ]
            })
        ));
        // Alternating small zero-mean noise so false-accept rate is 0% (<= 5%).
        let delta = if j % 2 == 0 { 0.05 } else { -0.05 };
        for r in 0..4u32 {
            trial_lines.push_str(&format!(
                "{}\n",
                serde_json::json!({
                    "job": job_id,
                    "index": r * 2 + 1,
                    "arm": "a",
                    "artifact": art_hash,
                    "lead_in": false,
                    "score": 1500.0
                })
            ));
            trial_lines.push_str(&format!(
                "{}\n",
                serde_json::json!({
                    "job": job_id,
                    "index": r * 2 + 2,
                    "arm": "b",
                    "artifact": art_hash,
                    "lead_in": false,
                    "score": 1500.0 + delta
                })
            ));
        }
    }
    fs::write(set_dir.join("jobs.jsonl"), jobs_lines).unwrap();
    fs::write(set_dir.join("trials.jsonl"), trial_lines).unwrap();

    let out_t10 = run_hx(&[
        "test",
        "m0",
        "M0-T10",
        "--toy-pack",
        toy.to_str().unwrap(),
        "--fixtures",
        tmp.path().to_str().unwrap(),
    ]);
    let stdout_t10 = String::from_utf8_lossy(&out_t10.stdout);
    let stderr_t10 = String::from_utf8_lossy(&out_t10.stderr);
    assert_eq!(
        out_t10.status.code(),
        Some(0),
        "M0-T10 failed:\nstdout={stdout_t10}\nstderr={stderr_t10}"
    );
    assert!(stdout_t10.contains("M0-T10 pass"), "stdout={stdout_t10}");
}

#[test]
fn hx_measure_chance_doctor_attest_cli_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let eval_root = tmp.path().join("eval");
    let repo = tmp.path().join("repo");
    let toy = toy_pack_dir();

    let base_commit = init_toy_git_repo(&repo);
    let gain12_commit = commit_toy_variant(&repo, &base_commit, "gain-1.2");
    let ceiling_commit = commit_toy_variant(&repo, &base_commit, "ceiling-3");
    let outside_commit = commit_toy_variant(&repo, &base_commit, "outside");

    let home_s = home.to_str().unwrap();
    let eval_s = eval_root.to_str().unwrap();
    let repo_s = repo.to_str().unwrap();
    let toy_s = toy.to_str().unwrap();

    // 1. `hx measure` candidate --wait -> exit 0, accepted, prints `spread provisional` (< 20 null jobs).
    let m_ok = run_hx(&[
        "--home",
        home_s,
        "--eval",
        eval_s,
        "--pack",
        toy_s,
        "--repo",
        repo_s,
        "measure",
        &gain12_commit,
        "--base",
        &base_commit,
        "--wait",
    ]);
    let m_stdout = String::from_utf8_lossy(&m_ok.stdout);
    let m_stderr = String::from_utf8_lossy(&m_ok.stderr);
    assert_eq!(
        m_ok.status.code(),
        Some(0),
        "hx measure failed:\nstdout={m_stdout}\nstderr={m_stderr}"
    );
    assert!(m_stdout.contains("outcome=accepted"), "stdout={m_stdout}");
    assert!(
        m_stdout.contains("spread provisional"),
        "expected spread provisional below 20 null jobs, stdout={m_stdout}"
    );

    // 2. `hx measure` path outside editable -> exit 1 (refused with reason path).
    let m_out = run_hx(&[
        "--home",
        home_s,
        "--eval",
        eval_s,
        "--pack",
        toy_s,
        "--repo",
        repo_s,
        "measure",
        &outside_commit,
        "--base",
        &base_commit,
    ]);
    let out_stdout = String::from_utf8_lossy(&m_out.stdout);
    assert_eq!(m_out.status.code(), Some(1), "stdout={out_stdout}");
    assert!(out_stdout.contains("reason=path"), "stdout={out_stdout}");

    // 3. `hx measure --kind ceiling` without `--removes` -> exit 2 (bad CLI).
    let bad_ceil = run_hx(&[
        "--home",
        home_s,
        "--pack",
        toy_s,
        "--repo",
        repo_s,
        "measure",
        &ceiling_commit,
        "--kind",
        "ceiling",
    ]);
    assert_eq!(bad_ceil.status.code(), Some(2));

    // 4. `hx measure --kind ceiling --removes alpha --wait` -> exit 0 (priced), then candidate & chance refused!
    let m_ceil = run_hx(&[
        "--home",
        home_s,
        "--eval",
        eval_s,
        "--pack",
        toy_s,
        "--repo",
        repo_s,
        "measure",
        &ceiling_commit,
        "--kind",
        "ceiling",
        "--removes",
        "alpha",
        "--base",
        &base_commit,
        "--wait",
    ]);
    assert_eq!(
        m_ceil.status.code(),
        Some(0),
        "ceiling failed: {}",
        String::from_utf8_lossy(&m_ceil.stdout)
    );

    let m_ceil_cand = run_hx(&[
        "--home",
        home_s,
        "--eval",
        eval_s,
        "--pack",
        toy_s,
        "--repo",
        repo_s,
        "measure",
        &ceiling_commit,
        "--base",
        &base_commit,
        "--wait",
    ]);
    assert_eq!(m_ceil_cand.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&m_ceil_cand.stdout).contains("marked_ceiling"),
        "stdout={}",
        String::from_utf8_lossy(&m_ceil_cand.stdout)
    );

    let ch_ceil = run_hx(&[
        "--home",
        home_s,
        "--pack",
        toy_s,
        "--repo",
        repo_s,
        "chance",
        &ceiling_commit,
    ]);
    assert_eq!(ch_ceil.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&ch_ceil.stdout).contains("marked_ceiling"));

    // 5. `hx chance` on uncalibrated lineage -> exit 1; after calibration -> exit 0 with chance in (0, 1) & bar.read recorded!
    let ch_uncal = run_hx(&[
        "--home",
        home_s,
        "--pack",
        toy_s,
        "--repo",
        repo_s,
        "chance",
        &gain12_commit,
        "--lineage",
        "new",
    ]);
    assert_eq!(ch_uncal.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&ch_uncal.stdout).contains("uncalibrated_lineage"));

    // Record calibration for `main` lineage via BenchService and test `hx chance` CLI.
    {
        let eval_agent = EvalAgent::new(&eval_root, "eval-1").unwrap();
        let mut bench = BenchService::open(&home, &toy, &repo).unwrap();
        let _ = eval_agent;
        let trees = vec![
            PanelTreeInput {
                tree_id: "tree-a".to_string(),
                series_id: Some("s1".to_string()),
                official_scores: vec![1500.1, 1500.3, 1499.9, 1500.2],
                local_mean: 1500.15,
                local_jobs: 2,
            },
            PanelTreeInput {
                tree_id: "tree-b".to_string(),
                series_id: Some("s2".to_string()),
                official_scores: vec![1500.9, 1501.1, 1500.7, 1501.0],
                local_mean: 1500.95,
                local_jobs: 2,
            },
        ];
        bench
            .calibrate_lineage("main", "eval-1", &trees, 0.55, None)
            .unwrap();
    }
    let ch_ok = run_hx(&[
        "--home",
        home_s,
        "--pack",
        toy_s,
        "--repo",
        repo_s,
        "--json",
        "chance",
        &gain12_commit,
        "--lineage",
        "main",
        "--predicted-mean",
        "1502.5",
    ]);
    let ch_ok_out = String::from_utf8_lossy(&ch_ok.stdout);
    assert_eq!(ch_ok.status.code(), Some(0), "stdout={ch_ok_out}");
    let ch_json: Value = serde_json::from_str(&ch_ok_out).unwrap();
    let p = ch_json["chance"]["chance"].as_f64().unwrap();
    assert!(p > 0.0 && p < 1.0, "chance={p}");

    // 6. `hx doctor --no-path-search` -> offline safe, 0 model calls, all unknown, exit 1, writes doctor.recorded to ledger!
    let doc = run_hx(&["--home", home_s, "--json", "doctor", "--no-path-search"]);
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    assert_eq!(doc.status.code(), Some(1), "stdout={doc_out}");
    let doc_json: Value = serde_json::from_str(&doc_out).unwrap();
    assert_eq!(doc_json["allow_live"], false);
    assert_eq!(doc_json["model_calls_made"], 0);

    // 7. `hx attest` records to ledger, lists with age, and rejects unknown provider/subject with exit 2!
    let att_bad = run_hx(&[
        "--home",
        home_s,
        "attest",
        "invalid-vendor",
        "overflow",
        "off",
    ]);
    assert_eq!(att_bad.status.code(), Some(2));

    let att_ok = run_hx(&[
        "--home",
        home_s,
        "attest",
        "claude",
        "overflow",
        "off",
        "--note",
        "checked settings page",
    ]);
    assert_eq!(att_ok.status.code(), Some(0));

    let att_list = run_hx(&["--home", home_s, "attest"]);
    assert_eq!(att_list.status.code(), Some(0));
    let att_list_out = String::from_utf8_lossy(&att_list.stdout);
    assert!(att_list_out.contains("claude"));
    assert!(att_list_out.contains("overflow"));
    assert!(att_list_out.contains("off"));

    // Verify ledger recorded `doctor.recorded`, `attest.recorded`, `bar.read`, `calibration.recorded`, `verdict.recorded`!
    let ledger = Ledger::open(&home).unwrap();
    assert!(ledger.verify().unwrap());
    let events = ledger.all_events().unwrap();
    for needed in [
        "ledger.opened",
        "pack.loaded",
        "artifact.built",
        "artifact.checked",
        "series.opened",
        "job.created",
        "job.changed",
        "trial.recorded",
        "verdict.recorded",
        "calibration.recorded",
        "bar.read",
        "doctor.recorded",
        "attest.recorded",
    ] {
        assert!(
            events.iter().any(|e| e.event_type == needed),
            "missing expected event type '{needed}' in ledger"
        );
    }

    let _ = remove_tree_force(&home);
    let _ = remove_tree_force(&eval_root);
}

#[test]
fn d57_m0_12_refuses_pairwise_and_tracks_judge_lock_changes() {
    let tmp = TempDir::new().unwrap();
    let pack_copy = tmp.path().join("toy-copy");
    copy_dir(&toy_pack_dir(), &pack_copy);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for exe in ["build", "check", "run", "official"] {
            fs::set_permissions(pack_copy.join(exe), fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    // Baseline load succeeds and is deterministic.
    let p1 = Pack::load(&pack_copy, None).unwrap();
    let p2 = Pack::load(&pack_copy, None).unwrap();
    assert_eq!(p1.judge_kind, "program");
    assert_eq!(p1.judge_lock, p2.judge_lock);

    // Changing `run`, `check`, or `[protocol]` produces a distinct `judge_lock`.
    let run_orig = fs::read_to_string(pack_copy.join("run")).unwrap();
    fs::write(pack_copy.join("run"), format!("{run_orig}\n# bump\n")).unwrap();
    let p_run = Pack::load(&pack_copy, None).unwrap();
    assert_ne!(p_run.judge_lock, p1.judge_lock);
    fs::write(pack_copy.join("run"), &run_orig).unwrap();

    let check_orig = fs::read_to_string(pack_copy.join("check")).unwrap();
    fs::write(pack_copy.join("check"), format!("{check_orig}\n# bump\n")).unwrap();
    let p_check = Pack::load(&pack_copy, None).unwrap();
    assert_ne!(p_check.judge_lock, p1.judge_lock);
    fs::write(pack_copy.join("check"), &check_orig).unwrap();

    let toml_orig = fs::read_to_string(pack_copy.join("pack.toml")).unwrap();
    fs::write(
        pack_copy.join("pack.toml"),
        toml_orig.replace("rounds = 4", "rounds = 6"),
    )
    .unwrap();
    let p_proto = Pack::load(&pack_copy, None).unwrap();
    assert_ne!(p_proto.judge_lock, p1.judge_lock);

    // kind = "pairwise" MUST be refused at load with a plain reason!
    fs::write(
        pack_copy.join("pack.toml"),
        toml_orig.replace("kind = \"program\"", "kind = \"pairwise\""),
    )
    .unwrap();
    let err = Pack::load(&pack_copy, None).unwrap_err();
    assert!(
        err.to_string()
            .contains("unsupported judge kind 'pairwise'"),
        "unexpected error: {err}"
    );
}
