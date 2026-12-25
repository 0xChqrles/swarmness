//! End-to-end M3 & M4 CLI acceptance tests covering:
//! - `hx approve` (list, per-tree approval, expiry/condition validation, revoke, standing rule, exit codes 0/1/2)
//! - `hx chance` enhanced with D39 release rule recommendation (`release` / `wait` / `never`)
//! - `hx test m3 M3-T01` .. `M3-T04`
//! - `hx test m4 M4-T01` and `M4-T02`
//! - `hx test pack packs/sim` (deterministic second pack conformance)

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chrono::{Duration, Utc};
use serde_json::Value;
use tempfile::TempDir;

use hx_bench::bench::BenchService;
use hx_bench::worker_zone::seed_bare_repo_from_tree;
use hx_core::{compute_artifact_hash, Ledger, Pack};
use hx_judge::PanelTreeInput;
use hx_release::controller::{stage_release, StagePreconditions};
use hx_release::export::{
    compute_tree_diff, export_release_tree, full_coverage_rules_reading, DeploymentScanConfig,
    ExportRequest,
};

fn hx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hx"))
}

fn toy_pack_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs/toy")
        .canonicalize()
        .expect("canonicalize packs/toy")
}

fn sim_pack_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs/sim")
        .canonicalize()
        .expect("canonicalize packs/sim")
}

fn run_hx(args: &[&str]) -> Output {
    Command::new(hx_bin())
        .args(args)
        .output()
        .expect("spawn hx")
}

#[test]
fn hx_approve_cli_lifecycle_and_exit_codes() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).unwrap();

    let toy = toy_pack_dir();
    let pack = Pack::load(&toy, None).unwrap();
    let mut ledger = Ledger::open(&home).unwrap();

    // Stage one clean export tree in the ledger.
    let parent_tree = pack.dir.join("tree");
    let parent_hash = compute_artifact_hash(&parent_tree).unwrap();
    let src_dir = work.join("src");
    fs::create_dir_all(src_dir.join("solver")).unwrap();
    fs::copy(
        parent_tree.join("solver/items"),
        src_dir.join("solver/items"),
    )
    .unwrap();
    fs::write(
        src_dir.join("solver/toy.toml"),
        "lineage = \"main\"\nbase_gain = 2.0\nsetup_s = 1.0\n",
    )
    .unwrap();

    let diff = compute_tree_diff(&parent_tree, &src_dir).unwrap();
    let reading = full_coverage_rules_reading("owner", &diff);
    let staged = export_release_tree(
        &mut ledger,
        &pack,
        &ExportRequest {
            commit_hash: "a".repeat(40),
            artifact_hash: None,
            included_commits: vec![],
            included_artifacts: vec![],
            exact_verified: true,
            fallback_checks: vec![],
            source_tree: src_dir,
            parent_tree,
            parent_tree_hash: parent_hash,
            staging_root: work.join("staging"),
            allow_override: None,
            notes_template_override: None,
            mechanism_summary: "clean pass".to_string(),
            lifted_pieces: vec![],
            credits: vec![],
            extra_notes_text: None,
            canaries: vec![],
            deployment: DeploymentScanConfig::default(),
            rules_reading: Some(reading),
            becomes_open: vec![],
        },
    )
    .unwrap();

    stage_release(
        &mut ledger,
        &staged.tree_hash,
        &StagePreconditions {
            is_champion: true,
            lineage_calibrated: true,
            export_report_hash: staged.report_blob_hash.clone(),
            second_run_staged: true,
            remaining_pieces_port_prepared: true,
            owner_or_armed_available_2h: true,
            lineage: "main".to_string(),
            evaluator_id: "eval-1".to_string(),
            predicted_mean: Some(1503.0),
            prediction_error: Some(0.25),
            calibration_id: Some("x1".to_string()),
            initial_chance: Some(0.86),
        },
    )
    .unwrap();
    drop(ledger);

    let home_s = home.to_str().unwrap();
    let future_exp = (Utc::now() + Duration::hours(4)).to_rfc3339();
    let past_exp = (Utc::now() - Duration::hours(1)).to_rfc3339();

    // 1. `hx approve` with no args lists staged release and standing_rule=off (exit 0).
    let list_out = run_hx(&["--home", home_s, "--json", "approve"]);
    assert_eq!(list_out.status.code(), Some(0));
    let list_json: Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_json["standing_rule"]["enabled"], false);
    assert_eq!(list_json["releases"].as_array().unwrap().len(), 1);
    assert_eq!(list_json["releases"][0]["state"], "staged");

    // 2. Missing `--expires` -> exit 2 (BadArgs).
    let bad_no_exp = run_hx(&["--home", home_s, "approve", &staged.tree_hash]);
    assert_eq!(bad_no_exp.status.code(), Some(2));

    // 3. Past `--expires` -> exit 1 (Refused).
    let past_out = run_hx(&[
        "--home",
        home_s,
        "approve",
        &staged.tree_hash,
        "--expires",
        &past_exp,
    ]);
    assert_eq!(past_out.status.code(), Some(1));

    // 4. Unknown tree hash -> exit 1 (Refused).
    let unknown_out = run_hx(&[
        "--home",
        home_s,
        "approve",
        "deadbeef",
        "--expires",
        &future_exp,
    ]);
    assert_eq!(unknown_out.status.code(), Some(1));

    // 5. Valid per-tree approval with condition -> exit 0, prints export summary + recommendation.
    let ok_out = run_hx(&[
        "--home",
        home_s,
        "--json",
        "approve",
        &staged.tree_hash,
        "--expires",
        &future_exp,
        "--if",
        "chance >= 0.85",
    ]);
    let ok_stdout = String::from_utf8_lossy(&ok_out.stdout);
    assert_eq!(ok_out.status.code(), Some(0), "stdout={ok_stdout}");
    let ok_json: Value = serde_json::from_str(&ok_stdout).unwrap();
    assert_eq!(ok_json["state"], "approved");
    assert_eq!(ok_json["tree"], staged.tree_hash);
    assert_eq!(ok_json["condition"], "chance >= 0.85");
    assert_eq!(ok_json["recommendation"], "release");

    // 6. Revoke approval -> exit 0, returns release to `staged`.
    let rev_out = run_hx(&[
        "--home",
        home_s,
        "--json",
        "approve",
        "--revoke",
        &staged.tree_hash,
        "--reason",
        "waiting for new data",
    ]);
    assert_eq!(rev_out.status.code(), Some(0));
    let rev_json: Value = serde_json::from_slice(&rev_out.stdout).unwrap();
    assert_eq!(rev_json["state"], "staged");
    assert_eq!(rev_json["revoked"], true);

    // 7. Standing rule: `--standing on` without condition -> exit 2; with expires+condition -> exit 0; then off -> exit 0.
    let st_bad = run_hx(&[
        "--home",
        home_s,
        "approve",
        "--standing",
        "on",
        "--expires",
        &future_exp,
    ]);
    assert_eq!(st_bad.status.code(), Some(2));

    let st_on = run_hx(&[
        "--home",
        home_s,
        "--json",
        "approve",
        "--standing",
        "on",
        "--expires",
        &future_exp,
        "--if",
        "chance >= 0.9",
    ]);
    assert_eq!(st_on.status.code(), Some(0));
    let st_on_json: Value = serde_json::from_slice(&st_on.stdout).unwrap();
    assert_eq!(st_on_json["enabled"], true);

    let st_off = run_hx(&["--home", home_s, "--json", "approve", "--standing", "off"]);
    assert_eq!(st_off.status.code(), Some(0));
    let st_off_json: Value = serde_json::from_slice(&st_off.stdout).unwrap();
    assert_eq!(st_off_json["enabled"], false);
}

#[test]
fn hx_chance_includes_m3_d39_release_recommendation() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("source.git");
    let toy = toy_pack_dir();

    let base_commit = seed_bare_repo_from_tree(&repo, &toy.join("tree"), "base").unwrap();
    {
        let mut bench = BenchService::open(&home, &toy, &repo).unwrap();
        let trees = vec![
            PanelTreeInput {
                tree_id: "t1".to_string(),
                series_id: Some("s1".to_string()),
                official_scores: vec![1500.1, 1500.3, 1499.9, 1500.2],
                local_mean: 1500.15,
                local_jobs: 2,
            },
            PanelTreeInput {
                tree_id: "t2".to_string(),
                series_id: Some("s2".to_string()),
                official_scores: vec![1500.8, 1501.0, 1500.6, 1500.9],
                local_mean: 1500.85,
                local_jobs: 2,
            },
        ];
        bench
            .calibrate_lineage("main", "eval-1", &trees, 0.55, None)
            .unwrap();
    }

    // High predicted mean -> D39 recommends `release`.
    let high_out = run_hx(&[
        "--home",
        home.to_str().unwrap(),
        "--pack",
        toy.to_str().unwrap(),
        "--repo",
        repo.to_str().unwrap(),
        "--json",
        "chance",
        &base_commit,
        "--lineage",
        "main",
        "--predicted-mean",
        "1503.5",
    ]);
    assert_eq!(high_out.status.code(), Some(0));
    let high_json: Value = serde_json::from_slice(&high_out.stdout).unwrap();
    assert_eq!(high_json["recommendation"], "release");
    assert!(high_json["recommendation_reason"]
        .as_str()
        .unwrap()
        .contains("80%"));

    // Low predicted mean -> D39 recommends `never`.
    let low_out = run_hx(&[
        "--home",
        home.to_str().unwrap(),
        "--pack",
        toy.to_str().unwrap(),
        "--repo",
        repo.to_str().unwrap(),
        "--json",
        "chance",
        &base_commit,
        "--lineage",
        "main",
        "--predicted-mean",
        "1501.0",
    ]);
    assert_eq!(low_out.status.code(), Some(0));
    let low_json: Value = serde_json::from_slice(&low_out.stdout).unwrap();
    assert_eq!(low_json["recommendation"], "never");
}

#[test]
fn hx_test_m3_offline_tests_pass_and_real_data_tests_report_not_run_unless_supplied() {
    let toy = toy_pack_dir();

    // 1. Offline M3-T03 and M3-T04 pass with exit 0 without private fixtures.
    for id in ["M3-T03", "M3-T04"] {
        let out = run_hx(&["test", "m3", id, "--toy-pack", toy.to_str().unwrap()]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{id} failed:\nstdout={stdout}\nstderr={stderr}"
        );
        assert!(
            stdout.contains(&format!("{id} pass")),
            "{id} output missing pass:\n{stdout}"
        );
    }

    // 2. M3-T01 and M3-T02 MUST honestly report `not run` (exit 1) when panel/fixtures are omitted.
    for id in ["M3-T01", "M3-T02"] {
        let out = run_hx(&["test", "m3", id, "--toy-pack", toy.to_str().unwrap()]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{id} without private data must exit 1 (not run), stdout={stdout}"
        );
        assert!(
            stdout.contains(&format!("{id} not run")),
            "{id} must report honest not run:\n{stdout}"
        );
    }

    // 3. Passing explicit panel & recorded-history fixtures runs full M3-T01 & M3-T02 end-to-end!
    let tmp = TempDir::new().unwrap();
    let fixtures_dir = tmp.path().join("fixtures");
    fs::create_dir_all(&fixtures_dir).unwrap();

    let panel_path = fixtures_dir.join("panel.json");
    let panel_json = serde_json::json!([
        {
            "tree_id": "pub-tree-1",
            "series_id": "s1",
            "official_scores": [1500.10, 1500.45, 1499.85, 1500.20],
            "local_mean": 1501.62,
            "local_jobs": 4
        },
        {
            "tree_id": "pub-tree-2",
            "series_id": "s2",
            "official_scores": [1500.90, 1501.25, 1500.65, 1501.00],
            "local_mean": 1502.48,
            "local_jobs": 4
        },
        {
            "tree_id": "pub-tree-3",
            "series_id": "s3",
            "official_scores": [1501.40, 1501.85, 1501.20, 1501.55],
            "local_mean": 1503.05,
            "local_jobs": 4
        },
        {
            "tree_id": "pub-tree-4",
            "series_id": "s4",
            "official_scores": [1502.15, 1501.90, 1502.35, 1502.00],
            "local_mean": 1503.56,
            "local_jobs": 4
        },
        {
            "tree_id": "pub-tree-5",
            "series_id": "s5",
            "official_scores": [1502.60, 1502.95, 1502.35, 1502.70],
            "local_mean": 1504.22,
            "local_jobs": 4
        }
    ]);
    fs::write(
        &panel_path,
        serde_json::to_string_pretty(&panel_json).unwrap(),
    )
    .unwrap();

    let history_path = fixtures_dir.join("history.json");
    let history_json = serde_json::json!({
        "bar": 1501.5,
        "step": 0.5,
        "max_in_flight": 1,
        "min_seconds_between_calls": 10,
        "window_rate_limit": [4, 60],
        "base_official_mean": 1501.2,
        "s_official": 0.55,
        "s_local": 0.125,
        "bad_draw_rate": 0.1,
        "calibration_offset": 0.0,
        "calibration_error": 0.20,
        "part_a": { "label": "part_a", "gain": 0.4, "queued_gain": 0.8, "hours": 2.0, "hazard": 0.05 },
        "part_b_repeats": [
            { "label": "part_b", "gain": 0.3, "queued_gain": 0.5, "hours": 2.0, "hazard": 0.05 },
            { "label": "part_b", "gain": 0.3, "queued_gain": 0.5, "hours": 2.0, "hazard": 0.05 }
        ],
        "part_c_no_approval": { "label": "part_c1", "gain": 2.5, "queued_gain": 0.0, "hours": 0.0, "hazard": 0.05 },
        "part_c_wrong_hash": { "label": "part_c2", "gain": 2.6, "queued_gain": 0.0, "hours": 0.0, "hazard": 0.05 },
        "part_de": { "label": "part_de", "gain": 2.8, "queued_gain": 0.0, "hours": 0.0, "hazard": 0.05 },
        "burst_count": 12,
        "burst_spacing_secs": 2
    });
    fs::write(
        &history_path,
        serde_json::to_string_pretty(&history_json).unwrap(),
    )
    .unwrap();

    let t01 = run_hx(&[
        "test",
        "m3",
        "M3-T01",
        "--toy-pack",
        toy.to_str().unwrap(),
        "--panel",
        panel_path.to_str().unwrap(),
    ]);
    let t01_out = String::from_utf8_lossy(&t01.stdout);
    let t01_err = String::from_utf8_lossy(&t01.stderr);
    assert_eq!(
        t01.status.code(),
        Some(0),
        "M3-T01 with --panel failed:\nstdout={t01_out}\nstderr={t01_err}"
    );
    assert!(t01_out.contains("M3-T01 pass"), "stdout={t01_out}");

    let t02 = run_hx(&[
        "test",
        "m3",
        "M3-T02",
        "--toy-pack",
        toy.to_str().unwrap(),
        "--real-fixtures",
        fixtures_dir.to_str().unwrap(),
    ]);
    let t02_out = String::from_utf8_lossy(&t02.stdout);
    let t02_err = String::from_utf8_lossy(&t02.stderr);
    assert_eq!(
        t02.status.code(),
        Some(0),
        "M3-T02 with --real-fixtures failed:\nstdout={t02_out}\nstderr={t02_err}"
    );
    assert!(t02_out.contains("M3-T02 pass"), "stdout={t02_out}");
}

#[test]
fn hx_test_pack_sim_and_m4_acceptance_tests_pass() {
    let sim = sim_pack_dir();

    // 1. `hx test pack packs/sim` passes all 9 conformance checks.
    let pack_out = run_hx(&["test", "pack", sim.to_str().unwrap()]);
    let pack_stdout = String::from_utf8_lossy(&pack_out.stdout);
    let pack_stderr = String::from_utf8_lossy(&pack_out.stderr);
    assert_eq!(
        pack_out.status.code(),
        Some(0),
        "hx test pack packs/sim failed:\nstdout={pack_stdout}\nstderr={pack_stderr}"
    );
    for check in [
        "load", "repeat", "exact", "wrong", "trial", "late", "device", "read", "clean",
    ] {
        assert!(
            pack_stdout.contains(check),
            "missing check '{check}' in output:\n{pack_stdout}"
        );
    }

    // 2. `hx test m4 M4-T01` and `M4-T02` both pass with exit 0.
    for id in ["M4-T01", "M4-T02"] {
        let out = run_hx(&["test", "m4", id, "--sim-pack", sim.to_str().unwrap()]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{id} failed:\nstdout={stdout}\nstderr={stderr}"
        );
        assert!(
            stdout.contains(&format!("{id} pass")),
            "{id} output missing pass:\n{stdout}"
        );
    }
}
