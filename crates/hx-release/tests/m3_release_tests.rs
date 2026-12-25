//! Comprehensive M3 Release acceptance and unit tests covering:
//! - M3-T01: 5-tree fixed calibration panel leave-one-out + running prediction table (M3-02)
//! - M3-T02a..e: Chronological public history replay against mock server (M3-07, M3-03, M3-04, M3-06)
//! - M3-T03 + M0-T05 rerun: Fail-closed export filter, all canaries, private leaks,
//!   missing credits, missing rules reader, filter errors, and ceiling/non-exact refusal (M3-01)
//! - M3-T04a/b: Mock official server dropped-reply single-submit & live bar/step change (M3-05, M3-06)
//! - Crash (`kill -9`/restart) in every state never causes a second submission (M3-06)
//! - D41 readiness preconditions, post-release class lowering, immediate redraw, bar-moved handler (M3-08)

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use tempfile::TempDir;

use hx_core::{compute_artifact_hash, CanarySpec, Ledger, Pack};
use hx_judge::{compute_calibration, compute_chance, LiveBar, PanelTreeInput};
use hx_release::approval::{
    approve_tree, current_standing_rule, evaluate_approval_live, revoke_approval,
    set_standing_rule, ApprovalCondition, ApprovalEvaluation, ApprovalSource,
};
use hx_release::controller::{
    evaluate_immediate_redraw, finalize_post_release, handle_bar_moved, load_release,
    stage_release, verify_credential_file_isolated, ConfirmedStackEntry, ControllerConfig,
    CopyObservation, CrashPoint, OpenPool, RedrawDecision, ReleaseController, ReleaseState,
    ReplayAction, ReplayEvent, ReplayPlayer, SendOutcome, StagePreconditions, UnknownResolution,
};
use hx_release::export::{
    compute_tree_diff, export_release_tree, full_coverage_rules_reading, matches_canary,
    CreditEntry, DeploymentScanConfig, ExportRequest, FallbackPieceCheck, LiftedPiece, LineRange,
    RulesReadingRecord,
};
use hx_release::mock_server::{
    MockOfficialServer, OfficialBackend, OfficialListItem, OfficialSubmitResponse,
    ToyPackOfficialServer,
};
use hx_release::panel::{
    fix_panel_trees, load_fixed_panel_trees, load_prediction_table, record_prediction,
    record_prediction_result, run_leave_one_out,
};
use hx_release::rule::{
    compute_base_change_keep_ratio, compute_exclusive_runs_k, decide_d39, estimate_field_hazard,
    estimate_official_spread_and_bad_draw, evaluate_release_rule, filter_like_conditions,
    BaseChangeDecay, OfficialRunObservation, PastReleaseExclusivity, PieceContribution,
    QueuedWorkItem, Recommendation, ReleaseRuleInput,
};
use hx_release::ReleaseError;

fn default_fixture_canaries() -> Vec<CanarySpec> {
    vec![
        CanarySpec {
            id: "k1".to_string(),
            text: "canary-7QF2-private-price".to_string(),
            plant_in: "claim".to_string(),
            class: "private".to_string(),
        },
        CanarySpec {
            id: "k2".to_string(),
            text: "canary-M8XD-dead-end".to_string(),
            plant_in: "closure".to_string(),
            class: "private".to_string(),
        },
        CanarySpec {
            id: "k3".to_string(),
            text: "canary-T4RW-note".to_string(),
            plant_in: "note".to_string(),
            class: "private".to_string(),
        },
        CanarySpec {
            id: "k4".to_string(),
            text: "canary-B9LP-path".to_string(),
            plant_in: "path".to_string(),
            class: "private".to_string(),
        },
        CanarySpec {
            id: "k5".to_string(),
            text: "canary-H3VC-sealed".to_string(),
            plant_in: "claim".to_string(),
            class: "sealed".to_string(),
        },
        CanarySpec {
            id: "k6".to_string(),
            text: "canary-Z6NJ-comment".to_string(),
            plant_in: "source_comment".to_string(),
            class: "private".to_string(),
        },
    ]
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn toy_pack_dir() -> PathBuf {
    workspace_root().join("packs").join("toy")
}

fn ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .expect("valid RFC3339 timestamp")
        .with_timezone(&Utc)
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let s = entry.path();
        let d = dst.join(entry.file_name());
        if s.is_dir() {
            copy_dir(&s, &d);
        } else {
            fs::copy(&s, &d).unwrap();
        }
    }
}

fn make_calibrated_main_record() -> hx_judge::CalibrationRecord {
    let trees = vec![
        PanelTreeInput {
            tree_id: "u1".to_string(),
            series_id: Some("s1".to_string()),
            official_scores: vec![1500.0, 1500.2, 1499.9, 1500.3],
            local_mean: 1500.1,
            local_jobs: 4,
        },
        PanelTreeInput {
            tree_id: "u2".to_string(),
            series_id: Some("s2".to_string()),
            official_scores: vec![1500.8, 1500.7, 1500.9, 1500.8],
            local_mean: 1500.8,
            local_jobs: 4,
        },
    ];
    compute_calibration("main", "eval-1", &trees, 0.55, 0.25).unwrap()
}

fn make_clean_export_fixture(
    tmp: &TempDir,
    ledger: &mut Ledger,
    pack: &Pack,
) -> (ExportRequest, PathBuf, PathBuf) {
    let parent_tree = tmp.path().join("parent_tree");
    let source_tree = tmp.path().join("source_tree");
    let staging_root = tmp.path().join("staging");

    copy_dir(&toy_pack_dir().join("tree"), &parent_tree);
    copy_dir(&toy_pack_dir().join("tree"), &source_tree);

    // Apply a clean change in solver/toy.toml.
    let updated_toml = "\
lineage = \"main\"
base_gain = 1.65
setup_s = 1.0
wrong_output = -1
wrong_all = false
fail_build = false
build_seconds = 0.0
run_seconds = 0.0
crash_at_trial = -1
";
    fs::write(source_tree.join("solver").join("toy.toml"), updated_toml).unwrap();

    // Place a private file beside allowed files (must be left out, never exported!).
    fs::write(
        source_tree.join("private_scratch.txt"),
        "secret private analysis canary-7QF2-private-price",
    )
    .unwrap();

    let parent_hash = compute_artifact_hash(&parent_tree).unwrap();
    // Compute expected diff over allowed files only by diffing against a filtered temp view.
    let expected_export_view = tmp.path().join("expected_view");
    copy_dir(
        &source_tree.join("solver"),
        &expected_export_view.join("solver"),
    );
    let diff = compute_tree_diff(&parent_tree, &expected_export_view).unwrap();
    let reading = full_coverage_rules_reading("owner", &diff);

    // Record exact artifact in ledger.
    let commit = "commit-clean-001";
    let art_hash = compute_artifact_hash(&expected_export_view).unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": art_hash,
                "commit": commit,
                "use": "candidate",
                "toolchain": "toy-1",
                "flags": "release",
                "expected_path": "fast",
            }),
        )
        .unwrap();
    ledger
        .append(
            "artifact.checked",
            "bench",
            json!({
                "hash": art_hash,
                "exact": true,
                "checks": {"full": true, "forced_on": true},
            }),
        )
        .unwrap();

    let req = ExportRequest {
        commit_hash: commit.to_string(),
        artifact_hash: Some(art_hash),
        included_commits: vec![],
        included_artifacts: vec![],
        exact_verified: true,
        fallback_checks: vec![FallbackPieceCheck {
            piece_id: "p1".to_string(),
            switch_name: "P1".to_string(),
            forced_on_passed: true,
        }],
        source_tree: source_tree.clone(),
        parent_tree: parent_tree.clone(),
        parent_tree_hash: parent_hash,
        staging_root: staging_root.clone(),
        allow_override: None,
        notes_template_override: None,
        mechanism_summary: "Shared intermediate buffer across two solver passes.".to_string(),
        lifted_pieces: vec![LiftedPiece {
            piece_id: "p_lift_1".to_string(),
            description: "compact pass ordering".to_string(),
        }],
        credits: vec![CreditEntry {
            piece_id: "p_lift_1".to_string(),
            public_item_id: "o-102".to_string(),
            attribution: "Compact pass ordering lifted from public submission".to_string(),
        }],
        extra_notes_text: None,
        canaries: default_fixture_canaries(),
        deployment: DeploymentScanConfig {
            evaluator_ids: vec!["eval-gpu-prod-01".to_string()],
            host_names: vec!["private-rig.internal".to_string()],
            zone_paths: vec!["/srv/hx/zone-h".to_string(), "/srv/hx/zone-w".to_string()],
            extra_forbidden: vec!["internal dead end method".to_string()],
        },
        rules_reading: Some(reading),
        becomes_open: vec!["p1".to_string()],
    };

    // Ensure pack is usable.
    assert!(!pack.manifest.export.allow.is_empty());
    (req, source_tree, staging_root)
}

fn make_rule_input(
    tree_id: &str,
    parent_official_mean: f64,
    measured_diff: f64,
    live_bar: LiveBar,
    now: DateTime<Utc>,
) -> ReleaseRuleInput {
    ReleaseRuleInput {
        tree_id: tree_id.to_string(),
        lineage: "main".to_string(),
        marked_ceiling: false,
        has_official_evaluator: true,
        live_bar: Some(live_bar),
        bar_record_id: "bar:1".to_string(),
        calibration: Some(make_calibrated_main_record()),
        calibration_id: "x1".to_string(),
        parent_item_id: "o-102".to_string(),
        parent_official_mean,
        measured_diff,
        diff_verdict_id: "v10".to_string(),
        s_local: 0.125,
        pieces: vec![PieceContribution {
            piece_id: "p1".to_string(),
            verdict_id: Some("v10".to_string()),
            is_rider: false,
            measured_gain: measured_diff,
        }],
        s_official: 0.55,
        bad_draw_rate: 0.1,
        past_exclusivity: vec![PastReleaseExclusivity {
            release_id: "r0".to_string(),
            exclusive_runs_scored: 2,
        }],
        exclusive_runs_override: None,
        queued_work: vec![],
        base_change_decays: vec![],
        service_jobs_per_hour: 8.0,
        hours_override: None,
        public_runs: vec![],
        target_conditions: BTreeMap::new(),
        now,
        hazard_window_hours: 2.0,
        hazard_override: Some(0.05),
    }
}

fn stage_clean_export_for_controller(
    tmp: &TempDir,
    ledger: &mut Ledger,
    pack: &Pack,
) -> (
    hx_release::export::StagedExport,
    hx_release::controller::ReleaseRecord,
) {
    let (req, _, _) = make_clean_export_fixture(tmp, ledger, pack);
    let staged_export = export_release_tree(ledger, pack, &req).unwrap();
    let pre = StagePreconditions {
        is_champion: true,
        lineage_calibrated: true,
        export_report_hash: staged_export.report_blob_hash.clone(),
        second_run_staged: true,
        remaining_pieces_port_prepared: true,
        owner_or_armed_available_2h: true,
        lineage: "main".to_string(),
        evaluator_id: "eval-1".to_string(),
        predicted_mean: Some(1503.2),
        prediction_error: Some(0.42),
        calibration_id: Some("x1".to_string()),
        initial_chance: Some(0.90),
    };
    let rec = stage_release(ledger, &staged_export.tree_hash, &pre).unwrap();
    (staged_export, rec)
}

// ===========================================================================
// M3-T01: The panel predicts (leave-one-out over 5 fixed trees + prediction table)
// ===========================================================================

#[test]
fn m3_t01_leave_one_out_panel_and_running_prediction_table() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();

    // 5 public trees of lineage `main` with true offset +2.0 and realistic noise.
    // 1 extra tree (6th) exists to verify fixing the 5 trees in ledger prevents cherry-picking.
    let panel_trees = vec![
        PanelTreeInput {
            tree_id: "u101".to_string(),
            series_id: Some("s1".to_string()),
            official_scores: vec![1499.8, 1500.3, 1500.1, 1499.9], // mean 1500.025
            local_mean: 1502.10,                                   // offset +2.075
            local_jobs: 4,
        },
        PanelTreeInput {
            tree_id: "u102".to_string(),
            series_id: Some("s2".to_string()),
            official_scores: vec![1500.9, 1500.6, 1501.1, 1500.7], // mean 1500.825
            local_mean: 1502.75,                                   // offset +1.925
            local_jobs: 4,
        },
        PanelTreeInput {
            tree_id: "u103".to_string(),
            series_id: Some("s3".to_string()),
            official_scores: vec![1501.4, 1501.8, 1501.3, 1501.5], // mean 1501.500
            local_mean: 1503.55,                                   // offset +2.050
            local_jobs: 4,
        },
        PanelTreeInput {
            tree_id: "u104".to_string(),
            series_id: Some("s4".to_string()),
            official_scores: vec![1502.1, 1501.7, 1502.3, 1502.0], // mean 1502.025
            local_mean: 1504.10,                                   // offset +2.075
            local_jobs: 4,
        },
        PanelTreeInput {
            tree_id: "u105".to_string(),
            series_id: Some("s5".to_string()),
            official_scores: vec![1502.5, 1502.9, 1502.6, 1502.4], // mean 1502.600
            local_mean: 1504.50,                                   // offset +1.900
            local_jobs: 4,
        },
    ];

    let fixed_ids: Vec<String> = panel_trees.iter().map(|t| t.tree_id.clone()).collect();
    let fixed = fix_panel_trees(&mut ledger, "main-v1", "eval-1", &fixed_ids).unwrap();
    assert_eq!(fixed.tree_ids.len(), 5);
    assert_eq!(
        load_fixed_panel_trees(&ledger, "main-v1").unwrap().unwrap(),
        fixed
    );

    // Refuses attempting to overwrite/cherry-pick an already-fixed panel.
    let re_fix = fix_panel_trees(&mut ledger, "main-v1", "eval-1", &fixed_ids);
    assert!(matches!(re_fix, Err(ReleaseError::Panel(_))));

    // Run leave-one-out: each fold calibrates on the other 4 trees.
    let report = run_leave_one_out(
        &ledger,
        "main-v1",
        "main",
        "eval-1",
        &panel_trees,
        0.55,
        0.25,
    )
    .unwrap();
    let summary = report.format_summary();
    assert!(summary.contains("width="));
    assert!(summary.contains("PASS"));
    assert_eq!(report.total_folds, 5);
    assert!(
        report.covered_count >= 4,
        "expected >= 4/5 covered, got {}/5:\n{summary}",
        report.covered_count
    );
    assert!(report.passed);
    for fold in &report.folds {
        assert_eq!(fold.training_tree_ids.len(), 4);
        assert!(!fold.training_tree_ids.contains(&fold.held_out_tree_id));
        assert!(fold.interval_width_units > 0.5 && fold.interval_width_units < 4.0);
    }

    // Also verify a badly drifted panel fails M3-T01 (< 4 of 5 covered).
    let broken_panel = vec![
        PanelTreeInput {
            tree_id: "b1".to_string(),
            series_id: None,
            official_scores: vec![1500.0, 1500.0, 1500.0, 1500.0],
            local_mean: 1500.0, // offset 0
            local_jobs: 8,
        },
        PanelTreeInput {
            tree_id: "b2".to_string(),
            series_id: None,
            official_scores: vec![1500.0, 1500.0, 1500.0, 1500.0],
            local_mean: 1500.0, // offset 0
            local_jobs: 8,
        },
        PanelTreeInput {
            tree_id: "b3".to_string(),
            series_id: None,
            official_scores: vec![1500.0, 1500.0, 1500.0, 1500.0],
            local_mean: 1500.0, // offset 0
            local_jobs: 8,
        },
        PanelTreeInput {
            tree_id: "b4".to_string(),
            series_id: None,
            official_scores: vec![1500.0, 1500.0, 1500.0, 1500.0],
            local_mean: 1490.0, // extreme negative drift -10
            local_jobs: 8,
        },
        PanelTreeInput {
            tree_id: "b5".to_string(),
            series_id: None,
            official_scores: vec![1500.0, 1500.0, 1500.0, 1500.0],
            local_mean: 1510.0, // extreme positive drift +10
            local_jobs: 8,
        },
    ];
    let bad_ids: Vec<String> = broken_panel.iter().map(|t| t.tree_id.clone()).collect();
    fix_panel_trees(&mut ledger, "broken-v1", "eval-1", &bad_ids).unwrap();
    let bad_report = run_leave_one_out(
        &ledger,
        "broken-v1",
        "main",
        "eval-1",
        &broken_panel,
        0.1,
        0.05,
    )
    .unwrap();
    assert!(!bad_report.passed);

    // Running `prediction.recorded` table: pre-result prediction then post-result update.
    record_prediction(
        &mut ledger,
        "release",
        "tree-aaa",
        "main",
        "eval-1",
        1502.05,
        0.44,
        Some("x1"),
        Some("r1"),
    )
    .unwrap();
    record_prediction_result(
        &mut ledger,
        "release",
        "tree-aaa",
        "main",
        "eval-1",
        1502.05,
        0.44,
        Some("x1"),
        Some("r1"),
        1502.18,
        1,
        json!({"queue_before": 0}),
    )
    .unwrap();
    // Add a miss to confirm misses are counted for margin widening.
    record_prediction(
        &mut ledger,
        "release",
        "tree-bbb",
        "main",
        "eval-1",
        1502.50,
        0.40,
        Some("x1"),
        Some("r2"),
    )
    .unwrap();
    record_prediction_result(
        &mut ledger,
        "release",
        "tree-bbb",
        "main",
        "eval-1",
        1502.50,
        0.40,
        Some("x1"),
        Some("r2"),
        1500.10,
        1,
        json!({"queue_before": 0}),
    )
    .unwrap();

    let table = load_prediction_table(&ledger).unwrap();
    assert_eq!(table.rows.len(), 2);
    assert_eq!(table.completed_count, 2);
    assert_eq!(table.covered_count, 1);
    assert_eq!(table.misses_count, 1);
}

// ===========================================================================
// M3-03 / D39 Release Rule, Evidence §3 Margin Table, Rider Zero-Credit
// ===========================================================================

#[test]
fn m3_03_evidence_margin_table_and_worked_examples() {
    // EVIDENCE.md §3 margin table for 80% chance, s_official = 0.55, s_local = 0:
    let m_exact_b01 = compute_chance(1500.0, 1500.0, 0.0, 0.55, 0.0, 0.0, 0.1, 1)
        .margin_for_80_pct
        .unwrap();
    assert!(
        (m_exact_b01 - 0.67).abs() < 0.05,
        "exact offset b=0.1 margin={m_exact_b01} (table ~+0.7)"
    );

    let m_05_b01 = compute_chance(1500.0, 1500.0, 0.0, 0.55, 0.5, 0.0, 0.1, 1)
        .margin_for_80_pct
        .unwrap();
    assert!(
        (m_05_b01 - 0.91).abs() < 0.05,
        "s_offset=0.5 b=0.1 margin={m_05_b01} (table ~+0.9)"
    );

    let m_10_b01 = compute_chance(1500.0, 1500.0, 0.0, 0.55, 1.0, 0.0, 0.1, 1)
        .margin_for_80_pct
        .unwrap();
    assert!(
        (m_10_b01 - 1.39).abs() < 0.05,
        "s_offset=1.0 b=0.1 margin={m_10_b01} (table ~+1.4)"
    );

    let m_exact_b0_1 = compute_chance(1500.0, 1500.0, 0.0, 0.55, 0.0, 0.0, 0.0, 1)
        .margin_for_80_pct
        .unwrap();
    assert!((m_exact_b0_1 - 0.46).abs() < 0.02);

    let m_05_b0_1 = compute_chance(1500.0, 1500.0, 0.0, 0.55, 0.5, 0.0, 0.0, 1)
        .margin_for_80_pct
        .unwrap();
    assert!((m_05_b0_1 - 0.625).abs() < 0.02);

    let m_exact_b0_2 = compute_chance(1500.0, 1500.0, 0.0, 0.55, 0.0, 0.0, 0.0, 2)
        .margin_for_80_pct
        .unwrap();
    assert!((m_exact_b0_2 - 0.07).abs() < 0.02);

    let m_05_b0_2 = compute_chance(1500.0, 1500.0, 0.0, 0.55, 0.5, 0.0, 0.0, 2)
        .margin_for_80_pct
        .unwrap();
    assert!((m_05_b0_2 - 0.26).abs() < 0.03);

    // Spec 08 §6.2 worked examples (s_official=0.55, s_offset=0.5, s_local=0.2, b=0.1):
    let ex_04 = compute_chance(1500.4, 1500.0, 0.0, 0.55, 0.5, 0.2, 0.1, 2);
    assert!((ex_04.chance_one_run - 0.63).abs() < 0.02);
    assert!((ex_04.chance - 0.81).abs() < 0.02);

    let ex_00 = compute_chance(1500.0, 1500.0, 0.0, 0.55, 0.5, 0.2, 0.1, 2);
    assert!((ex_00.chance_one_run - 0.45).abs() < 0.02);
    assert!((ex_00.chance - 0.63).abs() < 0.02);

    // Spec 08 §7.1 worked examples A, B, C, D:
    // A: P_now = 0.81 -> Release
    assert_eq!(decide_d39(0.81, 0.99, 0.0, 1.0).0, Recommendation::Release);
    // B: P_now = 0.63, P_later = 0.85, h = 0.02, hours = 6 -> 0.85*0.98^6 = 0.753 -> Wait
    assert_eq!(decide_d39(0.63, 0.85, 0.02, 6.0).0, Recommendation::Wait);
    // C: P_now = 0.63, P_later = 0.85, h = 0.11, hours = 6 -> 0.85*0.89^6 = 0.422 -> Release
    assert_eq!(decide_d39(0.63, 0.85, 0.11, 6.0).0, Recommendation::Release);
    // D: P_now = 0.45 -> Never, even if h = 0.99!
    assert_eq!(decide_d39(0.45, 0.45, 0.99, 10.0).0, Recommendation::Never);
}

#[test]
fn m3_03_rider_zero_credit_decay_like_conditions_and_provenance() {
    let now = ts("2027-01-14T12:00:00Z");

    // Exclusive runs k from watcher copy history.
    assert_eq!(compute_exclusive_runs_k(&[]), 1);
    assert_eq!(
        compute_exclusive_runs_k(&[
            PastReleaseExclusivity {
                release_id: "r1".into(),
                exclusive_runs_scored: 2,
            },
            PastReleaseExclusivity {
                release_id: "r2".into(),
                exclusive_runs_scored: 3,
            },
        ]),
        2
    );

    // Base-change keep ratio (median of 0.5/1.3 = 0.3846, 0.33/0.5 = 0.66).
    let decays = vec![
        BaseChangeDecay {
            piece_id: "p1".into(),
            record_id: "v1".into(),
            value_before: 1.3,
            value_after: 0.5,
        },
        BaseChangeDecay {
            piece_id: "p1".into(),
            record_id: "v2".into(),
            value_before: 0.5,
            value_after: 0.33,
        },
    ];
    let keep = compute_base_change_keep_ratio(&decays);
    assert!((keep - 0.5 * (0.5 / 1.3 + 0.33 / 0.5)).abs() < 1e-6);

    // Like-with-like filtering excludes runs with mismatched queue_before.
    let mut cond_0 = BTreeMap::new();
    cond_0.insert("queue_before".to_string(), json!(0));
    let mut cond_5 = BTreeMap::new();
    cond_5.insert("queue_before".to_string(), json!(5));

    let public_runs = vec![
        OfficialRunObservation {
            item_id: "o-201".into(),
            tree: "rival-a".into(),
            filed_at: now - Duration::minutes(40),
            scored_at: Some(now - Duration::minutes(30)),
            score: Some(1501.8),
            ours: false,
            conditions: cond_0.clone(),
        },
        OfficialRunObservation {
            item_id: "o-202".into(),
            tree: "rival-a".into(),
            filed_at: now - Duration::minutes(20),
            scored_at: Some(now - Duration::minutes(10)),
            score: Some(1501.6),
            ours: false,
            conditions: cond_0.clone(),
        },
        // Different condition: should be filtered out when target is queue_before=0.
        OfficialRunObservation {
            item_id: "o-203".into(),
            tree: "rival-a".into(),
            filed_at: now - Duration::minutes(15),
            scored_at: Some(now - Duration::minutes(5)),
            score: Some(1490.0),
            ours: false,
            conditions: cond_5,
        },
    ];
    assert_eq!(filter_like_conditions(&public_runs, &cond_0).len(), 2);
    let (s_est, b_est, n_scored) =
        estimate_official_spread_and_bad_draw(&public_runs, &cond_0, 3.0).unwrap();
    assert_eq!(n_scored, 2);
    assert!(s_est < 0.5);
    assert_eq!(b_est, 0.0);

    let (h, rate, _p_mean, used_ids) = estimate_field_hazard(
        &public_runs,
        &cond_0,
        LiveBar {
            bar: 1501.5,
            step: 0.5,
        },
        0.55,
        0.1,
        now,
        2.0,
    );
    assert!(h > 0.0 && h < 1.0);
    assert!((rate - 1.0).abs() < 1e-6);
    assert_eq!(used_ids, vec!["o-201".to_string(), "o-202".to_string()]);

    // Rider earns 0 credit (D22) and every input carries its ledger record ID.
    let mut input = make_rule_input(
        "tree-x",
        1500.8,
        1.9,
        LiveBar {
            bar: 1501.5,
            step: 0.5,
        },
        now,
    );
    input.hazard_override = None;
    input.public_runs = public_runs;
    input.target_conditions = cond_0;
    input.base_change_decays = decays;
    input.pieces.push(PieceContribution {
        piece_id: "p_rider".to_string(),
        verdict_id: Some("v99".to_string()),
        is_rider: true,
        measured_gain: 5.0, // must earn 0 credit!
    });
    input.queued_work = vec![
        QueuedWorkItem::PrivatePiece {
            piece_id: "p_q1".into(),
            verdict_id: "v21".into(),
            last_measured_gain: 0.8,
            is_rider: false,
            estimated_jobs: 4.0,
        },
        QueuedWorkItem::PrivatePiece {
            piece_id: "p_q_rider".into(),
            verdict_id: "v22".into(),
            last_measured_gain: 10.0,
            is_rider: true, // rider in queue also earns 0 credit!
            estimated_jobs: 2.0,
        },
        QueuedWorkItem::PricedQuestion {
            question_id: "q40".into(),
            price_claim_id: "c88".into(),
            ceiling_value: 2.0,
            capture_ratio: 0.25,
            estimated_jobs: 4.0,
        },
    ];

    let decision = evaluate_release_rule(&input).unwrap();
    assert!((decision.m_now - (1500.8 + 1.9)).abs() < 1e-9);
    let expected_queued = (0.8 + 2.0 * 0.25) * keep;
    assert!((decision.queued_discounted_gain - expected_queued).abs() < 1e-9);
    assert_eq!(decision.provenance.rider_ids_zero_credit, vec!["p_rider"]);
    assert_eq!(decision.provenance.parent_item_id, "o-102");
    assert_eq!(decision.provenance.diff_verdict_id, "v10");
    assert_eq!(decision.provenance.calibration_id, "x1");
    assert_eq!(decision.provenance.bar_record_id, "bar:1");
    assert_eq!(decision.provenance.decay_record_ids, vec!["v1", "v2"]);
}

// ===========================================================================
// M3-T03 + M0-T05 rerun: Export filter fail-closed, all canaries, credits, reader
// ===========================================================================

#[test]
fn m3_t03_clean_export_excludes_private_files_and_generates_report() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();
    let (req, _, staging_root) = make_clean_export_fixture(&tmp, &mut ledger, &pack);

    let staged = export_release_tree(&mut ledger, &pack, &req).unwrap();
    assert_eq!(staged.report.scan.matches, 0);
    assert_eq!(staged.report.left_out, 1); // private_scratch.txt held back, count only!
    assert!(!staged.staged_tree_dir.join("private_scratch.txt").exists());
    assert!(staged.staged_tree_dir.join("solver/toy.toml").is_file());
    assert!(staged.notes_text.contains(&staged.tree_hash));
    assert!(staged.notes_text.contains("o-102"));
    assert!(staged.diff_text.contains("base_gain = 1.65"));
    assert!(ledger.read_blob(&staged.report_blob_hash).is_ok());
    assert!(ledger.read_blob(&staged.report.notes).is_ok());
    assert!(ledger.read_blob(&staged.report.diff_hash).is_ok());
    assert!(staging_root.join(&staged.tree_hash).is_dir());
}

#[test]
fn m3_t03_blocks_every_canary_variant_private_claims_prices_ids_and_deployment() {
    // First test canary matcher directly on case, underscore, and line-break splits.
    assert!(matches_canary(
        "CANARY_7QF2_PRIVATE_PRICE",
        "canary-7QF2-private-price"
    ));
    assert!(matches_canary(
        "prefix canary-7QF2-\n  private-price suffix",
        "canary-7QF2-private-price"
    ));
    assert!(matches_canary(
        "canary-M8XD-\r\n\tdead_end",
        "canary-M8XD-dead-end"
    ));

    let pack = Pack::load(&toy_pack_dir(), None).unwrap();
    let canaries = default_fixture_canaries();

    // Plant every canary k1..k6 in turn in claims, notes, filenames, paths, and source comments.
    for canary in &canaries {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (mut req, source_tree, staging_root) =
            make_clean_export_fixture(&tmp, &mut ledger, &pack);

        match canary.plant_in.as_str() {
            "note" => {
                req.mechanism_summary = format!("Improved loop with {} applied", canary.text);
            }
            "path" => {
                let bad_file = source_tree
                    .join("solver")
                    .join(format!("{}.txt", canary.text));
                fs::write(&bad_file, "harmless content").unwrap();
            }
            "source_comment" => {
                // Split across a line break with uppercase + underscores to verify variant matching!
                let split_variant = canary
                    .text
                    .to_ascii_uppercase()
                    .replace('-', "_")
                    .replacen('_', "_\n# ", 1);
                let p = source_tree.join("solver").join("toy.toml");
                let mut content = fs::read_to_string(&p).unwrap();
                content.push_str(&format!("\n# {split_variant}\n"));
                fs::write(&p, content).unwrap();
            }
            _ => {
                // Plant in a private/sealed claim in the ledger AND leak it into source file!
                let cls = canary.class.as_str();
                let mut claim_data = json!({
                    "id": "c77",
                    "kind": "fact",
                    "statement": format!("Private finding: {}", canary.text),
                    "origin": "derived",
                    "evidence": [],
                    "class": cls,
                });
                if cls == "sealed" {
                    claim_data
                        .as_object_mut()
                        .unwrap()
                        .insert("sealed_to".to_string(), json!("claude"));
                }
                ledger.append("claim.added", "runner", claim_data).unwrap();
                let p = source_tree.join("solver").join("toy.toml");
                let mut content = fs::read_to_string(&p).unwrap();
                content.push_str(&format!("\n# {}\n", canary.text));
                fs::write(&p, content).unwrap();
            }
        }

        let err = export_release_tree(&mut ledger, &pack, &req).unwrap_err();
        assert!(
            matches!(err, ReleaseError::ExportRefused { ref step, .. } if step == "scan"),
            "canary {} ({}) must be refused at scan step, got: {err}",
            canary.id,
            canary.plant_in
        );
        // Fail closed: staging_root must contain NO exported tree!
        let remaining: Vec<_> = fs::read_dir(&staging_root)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert!(
            remaining.is_empty(),
            "nothing must be exported on canary {} refusal",
            canary.id
        );
    }

    // Also test private price, dead-end closure, ledger record ID, deployment path, and extra notes text.
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c88",
                "kind": "price",
                "statement": "Removing alpha overhead gains 3.47 units",
                "origin": "measured",
                "evidence": [],
                "class": "private",
                "removed": "alpha",
                "value": 3.47,
                "se": 0.18,
                "jobs": 2,
                "pool": "alpha",
            }),
        )
        .unwrap();

    // 1. Leaked private price in public notes
    let (mut req_price, _, staging_root) = make_clean_export_fixture(&tmp, &mut ledger, &pack);
    req_price.mechanism_summary = "Optimization worth +3.47 on local card".to_string();
    assert!(matches!(
        export_release_tree(&mut ledger, &pack, &req_price),
        Err(ReleaseError::ExportRefused { ref step, .. }) if step == "scan"
    ));
    assert!(fs::read_dir(&staging_root).unwrap().next().is_none());

    // 2. Leaked ledger record ID `c88` in notes
    let (mut req_id, _, _) = make_clean_export_fixture(&tmp, &mut ledger, &pack);
    req_id.mechanism_summary = "Based on c88 measurement".to_string();
    assert!(matches!(
        export_release_tree(&mut ledger, &pack, &req_id),
        Err(ReleaseError::ExportRefused { ref step, .. }) if step == "scan"
    ));

    // 3. Leaked deployment zone path in notes
    let (mut req_zone, _, _) = make_clean_export_fixture(&tmp, &mut ledger, &pack);
    req_zone.mechanism_summary = "Built inside /srv/hx/zone-h".to_string();
    assert!(matches!(
        export_release_tree(&mut ledger, &pack, &req_zone),
        Err(ReleaseError::ExportRefused { ref step, .. }) if step == "scan"
    ));

    // 4. Extra notes text outside template refused at step 3
    let (mut req_extra, _, _) = make_clean_export_fixture(&tmp, &mut ledger, &pack);
    req_extra.extra_notes_text = Some("Ad-hoc method notes".to_string());
    assert!(matches!(
        export_release_tree(&mut ledger, &pack, &req_extra),
        Err(ReleaseError::ExportRefused { ref step, ref reason, .. })
            if step == "notes" && reason == "text_outside_template"
    ));
}

#[test]
fn m3_t03_missing_credit_missing_reader_filter_errors_and_m0_t05_ceiling() {
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();

    // 1. Missing credit for lifted piece -> refused, nothing exported.
    {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (mut req, _, staging_root) = make_clean_export_fixture(&tmp, &mut ledger, &pack);
        req.credits.clear();
        let err = export_release_tree(&mut ledger, &pack, &req).unwrap_err();
        assert!(matches!(
            err,
            ReleaseError::ExportRefused { ref step, ref reason, .. }
                if step == "notes" && reason == "missing_credit"
        ));
        assert!(fs::read_dir(&staging_root).unwrap().next().is_none());
    }

    // 2. Missing rules reader or uncovered changed line -> refused, nothing exported.
    {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (mut req, _, staging_root) = make_clean_export_fixture(&tmp, &mut ledger, &pack);
        req.rules_reading = None;
        let err = export_release_tree(&mut ledger, &pack, &req).unwrap_err();
        assert!(matches!(
            err,
            ReleaseError::ExportRefused { ref step, ref reason, .. }
                if step == "rules" && reason == "missing_rules_reading"
        ));
        assert!(fs::read_dir(&staging_root).unwrap().next().is_none());

        // Partial coverage missing line 2 (`base_gain = 1.65`)
        let diff_hash = {
            let expected = tmp.path().join("v");
            copy_dir(&req.source_tree.join("solver"), &expected.join("solver"));
            compute_tree_diff(&req.parent_tree, &expected)
                .unwrap()
                .diff_hash
        };
        let mut partial_ranges = BTreeMap::new();
        partial_ranges.insert(
            "solver/toy.toml".to_string(),
            vec![LineRange { start: 1, end: 1 }],
        );
        req.rules_reading = Some(RulesReadingRecord {
            reader: "owner".to_string(),
            diff_hash,
            ranges_by_file: partial_ranges,
        });
        let err2 = export_release_tree(&mut ledger, &pack, &req).unwrap_err();
        assert!(matches!(
            err2,
            ReleaseError::ExportRefused { ref step, ref reason, .. }
                if step == "rules" && reason == "uncovered_changed_line"
        ));
        assert!(fs::read_dir(&staging_root).unwrap().next().is_none());
    }

    // 3. Filter fails closed on missing allow-list, pattern matching nothing, symlink, unreadable file.
    {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (mut req, source_tree, staging_root) =
            make_clean_export_fixture(&tmp, &mut ledger, &pack);

        // Empty allow-list
        req.allow_override = Some(vec![]);
        assert!(matches!(
            export_release_tree(&mut ledger, &pack, &req),
            Err(ReleaseError::ExportRefused { ref reason, .. }) if reason == "empty_allow_list"
        ));
        assert!(fs::read_dir(&staging_root).unwrap().next().is_none());

        // Pattern matching nothing
        req.allow_override = Some(vec!["solver/**".into(), "nonexistent/**".into()]);
        assert!(matches!(
            export_release_tree(&mut ledger, &pack, &req),
            Err(ReleaseError::ExportRefused { ref reason, .. }) if reason == "pattern_matched_nothing"
        ));
        assert!(fs::read_dir(&staging_root).unwrap().next().is_none());

        // Missing notes_template
        req.allow_override = None;
        req.notes_template_override = Some(None);
        assert!(matches!(
            export_release_tree(&mut ledger, &pack, &req),
            Err(ReleaseError::ExportRefused { ref reason, .. }) if reason == "missing_notes_template"
        ));
        req.notes_template_override = None;

        // Symlink inside allowed directory
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link_path = source_tree.join("solver").join("link_leak");
            symlink(source_tree.join("private_scratch.txt"), &link_path).unwrap();
            assert!(matches!(
                export_release_tree(&mut ledger, &pack, &req),
                Err(ReleaseError::ExportRefused { ref reason, .. }) if reason == "symlink_not_allowed"
            ));
            fs::remove_file(&link_path).unwrap();
            assert!(fs::read_dir(&staging_root).unwrap().next().is_none());

            // Unreadable allowed file (chmod 0o000)
            use std::os::unix::fs::PermissionsExt;
            let target = source_tree.join("solver").join("toy.toml");
            fs::set_permissions(&target, fs::Permissions::from_mode(0o000)).unwrap();
            let res = export_release_tree(&mut ledger, &pack, &req);
            fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(matches!(
                res,
                Err(ReleaseError::ExportRefused { ref reason, .. }) if reason == "unreadable_file"
            ));
            assert!(fs::read_dir(&staging_root).unwrap().next().is_none());
        }
    }

    // 4. M0-T05 rerun: ceiling (`never_exact`), non-exact, and failed forced-on fallback are refused!
    {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (mut req, _, staging_root) = make_clean_export_fixture(&tmp, &mut ledger, &pack);

        // Non-exact refused
        req.exact_verified = false;
        assert!(matches!(
            export_release_tree(&mut ledger, &pack, &req),
            Err(ReleaseError::ExportRefused { ref reason, .. }) if reason == "not_exact"
        ));
        req.exact_verified = true;

        // Failed fallback forced-on refused
        req.fallback_checks[0].forced_on_passed = false;
        assert!(matches!(
            export_release_tree(&mut ledger, &pack, &req),
            Err(ReleaseError::ExportRefused { ref reason, .. }) if reason == "fallback_not_forced_on"
        ));
        req.fallback_checks[0].forced_on_passed = true;

        // Ceiling commit permanently marked `never_exact` refused!
        ledger
            .append(
                "artifact.built",
                "bench",
                json!({
                    "hash": "deadbeef00000000000000000000000000000000000000000000000000000001",
                    "commit": "commit-ceiling-999",
                    "use": "ceiling",
                    "toolchain": "toy-1",
                    "flags": "release",
                }),
            )
            .unwrap();
        req.included_commits.push("commit-ceiling-999".to_string());
        assert!(matches!(
            export_release_tree(&mut ledger, &pack, &req),
            Err(ReleaseError::ExportRefused { ref step, ref reason, .. })
                if step == "marks" && reason == "marked_ceiling"
        ));
        assert!(fs::read_dir(&staging_root).unwrap().next().is_none());
    }
}

// ===========================================================================
// M3-04 / D40: Approvals, standing rule off by default, leg refusal
// ===========================================================================

#[test]
fn m3_04_approvals_tree_binding_expiry_revoke_standing_and_owner_only() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();
    let (staged, rec) = stage_clean_export_for_controller(&tmp, &mut ledger, &pack);
    let now = ts("2027-01-14T12:00:00Z");

    // Standing rule is OFF by default!
    assert!(!current_standing_rule(&ledger).unwrap().enabled);

    // Leg / runner / bench CANNOT write an approval or enable standing rule!
    for bad_actor in ["leg", "runner", "bench", "watcher", "release"] {
        let err = approve_tree(
            &mut ledger,
            bad_actor,
            &rec.id,
            &staged.tree_hash,
            now + Duration::hours(2),
            None,
            now,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            ReleaseError::ApprovalRefused { ref reason, .. } if reason == "owner_only"
        ));

        let err2 = set_standing_rule(
            &mut ledger,
            bad_actor,
            true,
            Some(now + Duration::hours(2)),
            Some(ApprovalCondition::parse("chance >= 0.90").unwrap()),
            now,
        )
        .unwrap_err();
        assert!(matches!(
            err2,
            ReleaseError::ApprovalRefused { ref reason, .. } if reason == "owner_only"
        ));
    }

    // Wrong tree hash refused at approval time!
    let wrong_hash_err = approve_tree(
        &mut ledger,
        "owner",
        &rec.id,
        "wrong-tree-hash",
        now + Duration::hours(2),
        None,
        now,
    )
    .unwrap_err();
    assert!(matches!(
        wrong_hash_err,
        ReleaseError::ApprovalRefused { ref reason, .. } if reason == "tree_hash_mismatch"
    ));

    // Past expiry refused!
    let past_err = approve_tree(
        &mut ledger,
        "owner",
        &rec.id,
        &staged.tree_hash,
        now - Duration::minutes(1),
        None,
        now,
    )
    .unwrap_err();
    assert!(matches!(
        past_err,
        ReleaseError::ApprovalRefused { ref reason, .. } if reason == "expiry_in_past"
    ));

    // Grant conditional approval: chance >= 0.85 before +2h.
    let cond = ApprovalCondition::parse("chance >= 0.85").unwrap();
    approve_tree(
        &mut ledger,
        "owner",
        &rec.id,
        &staged.tree_hash,
        now + Duration::hours(2),
        Some(cond),
        now,
    )
    .unwrap();

    // True condition + matching tree -> Valid.
    assert!(matches!(
        evaluate_approval_live(&ledger, &rec.id, &staged.tree_hash, 0.88, 0, 2, now).unwrap(),
        ApprovalEvaluation::Valid {
            source: ApprovalSource::PerTree,
            ..
        }
    ));
    // False condition -> Denied.
    assert!(matches!(
        evaluate_approval_live(&ledger, &rec.id, &staged.tree_hash, 0.82, 0, 2, now).unwrap(),
        ApprovalEvaluation::Denied { ref reason, .. } if reason == "condition_false"
    ));
    // Wrong tree hash -> Denied.
    assert!(matches!(
        evaluate_approval_live(&ledger, &rec.id, "other-tree", 0.95, 0, 2, now).unwrap(),
        ApprovalEvaluation::Denied { ref reason, .. } if reason == "tree_hash_mismatch"
    ));
    // Expired -> Denied.
    assert!(matches!(
        evaluate_approval_live(
            &ledger,
            &rec.id,
            &staged.tree_hash,
            0.95,
            0,
            2,
            now + Duration::hours(3),
        )
        .unwrap(),
        ApprovalEvaluation::Denied { ref reason, .. } if reason == "approval_expired"
    ));
    // Exclusive runs exhausted (2 of 2 already sent) -> Denied.
    assert!(matches!(
        evaluate_approval_live(&ledger, &rec.id, &staged.tree_hash, 0.95, 2, 2, now).unwrap(),
        ApprovalEvaluation::Denied { ref reason, .. } if reason == "exclusive_runs_exhausted"
    ));

    // Revoke returns release to `staged`.
    revoke_approval(
        &mut ledger,
        "owner",
        &rec.id,
        &staged.tree_hash,
        "changed mind",
    )
    .unwrap();
    assert_eq!(
        load_release(&ledger, &rec.id).unwrap().unwrap().state,
        ReleaseState::Staged
    );
    assert!(matches!(
        evaluate_approval_live(&ledger, &rec.id, &staged.tree_hash, 0.95, 0, 2, now).unwrap(),
        ApprovalEvaluation::Denied { ref reason, .. } if reason == "approval_revoked"
    ));

    // Standing rule switched on by owner works for a newly staged tree without per-tree approval.
    let standing = set_standing_rule(
        &mut ledger,
        "owner",
        true,
        Some(now + Duration::hours(4)),
        Some(ApprovalCondition::parse("chance >= 0.88").unwrap()),
        now,
    )
    .unwrap();
    assert!(standing.enabled);

    let pre2 = StagePreconditions {
        is_champion: true,
        lineage_calibrated: true,
        export_report_hash: staged.report_blob_hash.clone(),
        second_run_staged: true,
        remaining_pieces_port_prepared: true,
        owner_or_armed_available_2h: true,
        lineage: "main".to_string(),
        evaluator_id: "eval-1".to_string(),
        predicted_mean: None,
        prediction_error: None,
        calibration_id: None,
        initial_chance: None,
    };
    let rec2 = stage_release(&mut ledger, &staged.tree_hash, &pre2).unwrap();
    assert!(matches!(
        evaluate_approval_live(&ledger, &rec2.id, &staged.tree_hash, 0.91, 0, 2, now).unwrap(),
        ApprovalEvaluation::Valid {
            source: ApprovalSource::StandingRule,
            ..
        }
    ));
    assert!(matches!(
        evaluate_approval_live(&ledger, &rec2.id, &staged.tree_hash, 0.85, 0, 2, now).unwrap(),
        ApprovalEvaluation::Denied { ref reason, .. } if reason == "condition_false"
    ));

    // Turn standing rule back off.
    set_standing_rule(&mut ledger, "owner", false, None, None, now).unwrap();
    assert!(!current_standing_rule(&ledger).unwrap().enabled);
}

// ===========================================================================
// M3-05: Mock official server switches (ToyPackOfficialServer + MockOfficialServer)
// ===========================================================================

#[test]
fn m3_05_mock_server_switches_and_exact_counters() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();
    let (staged, _) = stage_clean_export_for_controller(&tmp, &mut ledger, &pack);
    let t0 = ts("2027-01-14T12:00:00Z");

    // 1. Subprocess ToyPackOfficialServer wrapping real `packs/toy/official`!
    let mut toy_srv = ToyPackOfficialServer::from_toy_pack(&toy_pack_dir(), tmp.path()).unwrap();
    let r1 = toy_srv.read(t0).unwrap();
    assert_eq!(r1.bar, 1501.5);
    assert_eq!(r1.step, 0.5);

    // Change bar & step switches
    toy_srv.set_bar(1502.25).unwrap();
    toy_srv.set_step(1.25).unwrap();
    let r2 = toy_srv.read(t0 + Duration::seconds(10)).unwrap();
    assert_eq!(r2.bar, 1502.25);
    assert_eq!(r2.step, 1.25);

    // Refuse switch
    toy_srv.set_refuse(Some("rate_limit".to_string())).unwrap();
    let sub_ref = toy_srv
        .submit(
            &staged.staged_tree_dir,
            &staged.notes_path,
            t0 + Duration::seconds(20),
        )
        .unwrap();
    assert_eq!(
        sub_ref,
        OfficialSubmitResponse::Refused {
            reason: "rate_limit".to_string()
        }
    );
    toy_srv.set_refuse(None).unwrap();

    // Delay + drop_reply switch
    toy_srv.set_delay_s(0.0).unwrap();
    toy_srv.set_drop_reply(true).unwrap();
    let sub_drop = toy_srv
        .submit(
            &staged.staged_tree_dir,
            &staged.notes_path,
            t0 + Duration::seconds(30),
        )
        .unwrap();
    assert_eq!(sub_drop, OfficialSubmitResponse::Unknown);
    let r3 = toy_srv.read(t0 + Duration::seconds(40)).unwrap();
    let found = r3
        .items
        .iter()
        .find(|it| it.tree == staged.tree_hash && it.ours)
        .expect("dropped reply item must appear in toy official public list");
    let wait_resp = toy_srv
        .wait(&found.id, 1.0, t0 + Duration::seconds(50))
        .unwrap();
    assert_eq!(wait_resp.state, "scored");
    assert!(wait_resp.score.is_some());

    let stats = toy_srv.stats();
    assert_eq!(stats.read_calls, 3);
    assert_eq!(stats.submit_calls, 2);
    assert_eq!(stats.wait_calls, 1);
    assert_eq!(stats.accepted_submissions, 1);
    assert_eq!(stats.refused_submissions, 1);
    assert_eq!(stats.dropped_reply_submissions, 1);
    let (toy_r, toy_s, toy_w) = toy_srv.toy_state_call_counts().unwrap();
    assert_eq!(
        toy_r, 3,
        "submit must not fire uncounted extra ./official read calls"
    );
    assert_eq!(toy_s, 2);
    assert_eq!(toy_w, 1);

    // 2. Virtual-clock MockOfficialServer: delay, in_flight limit, call-rate limit
    let mut mock = MockOfficialServer::new(1501.5, 0.5, vec![]);
    mock.set_delay_s(300.0);
    mock.set_max_in_flight(1);
    mock.set_min_seconds_between_calls(30);

    let s1 = mock
        .submit(&staged.staged_tree_dir, &staged.notes_path, t0)
        .unwrap();
    let id1 = match s1 {
        OfficialSubmitResponse::Accepted { id } => id,
        other => panic!("expected accepted, got {other:?}"),
    };
    // Rate-limited at +5s
    let s2 = mock
        .submit(
            &staged.staged_tree_dir,
            &staged.notes_path,
            t0 + Duration::seconds(5),
        )
        .unwrap();
    assert_eq!(
        s2,
        OfficialSubmitResponse::Refused {
            reason: "rate_limit".to_string()
        }
    );
    // In-flight limited at +60s (delay is 300s)
    let s3 = mock
        .submit(
            &staged.staged_tree_dir,
            &staged.notes_path,
            t0 + Duration::seconds(60),
        )
        .unwrap();
    assert_eq!(
        s3,
        OfficialSubmitResponse::Refused {
            reason: "in_flight_limit".to_string()
        }
    );
    // After delay elapses (+310s), wait reports scored and in_flight drops to 0.
    let w = mock.wait(&id1, 0.0, t0 + Duration::seconds(310)).unwrap();
    assert_eq!(w.state, "scored");
    assert_eq!(mock.read(t0 + Duration::seconds(350)).unwrap().in_flight, 0);
}

// ===========================================================================
// M3-T04a & M3-T04b: Dropped reply single-submit + Moved bar/step invalidates condition
// ===========================================================================

#[test]
fn m3_t04a_dropped_reply_searches_public_list_and_counts_exactly_one_submission() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();
    let (staged, rec) = stage_clean_export_for_controller(&tmp, &mut ledger, &pack);
    let t0 = ts("2027-01-14T12:00:00Z");

    approve_tree(
        &mut ledger,
        "owner",
        &rec.id,
        &staged.tree_hash,
        t0 + Duration::hours(2),
        Some(ApprovalCondition::parse("chance >= 0.85").unwrap()),
        t0,
    )
    .unwrap();

    // Run M3-T04a against the real `packs/toy/official` subprocess server!
    let mut server = ToyPackOfficialServer::from_toy_pack(&toy_pack_dir(), tmp.path()).unwrap();
    server.set_drop_reply(true).unwrap();

    let mut ctrl = ReleaseController::new(ControllerConfig {
        min_seconds_between_calls: 0,
        ..ControllerConfig::default()
    });
    let rule_input = make_rule_input(
        &staged.tree_hash,
        1500.8,
        2.5, // m = 1503.3 vs pass_mark 1502.0 -> P_now > 95%
        LiveBar {
            bar: 1501.5,
            step: 0.5,
        },
        t0,
    );

    let send_out = ctrl
        .try_send(
            &mut ledger,
            &mut server,
            &rec.id,
            &staged.staged_tree_dir,
            &staged.notes_path,
            rule_input.clone(),
            2,
            t0,
            None,
        )
        .unwrap();
    assert!(matches!(send_out, SendOutcome::UnknownReply { .. }));
    assert_eq!(
        load_release(&ledger, &rec.id).unwrap().unwrap().state,
        ReleaseState::Unknown
    );
    assert_eq!(server.stats().submit_calls, 1);

    // Calling try_send again while `unknown` MUST NOT submit!
    let blocked = ctrl
        .try_send(
            &mut ledger,
            &mut server,
            &rec.id,
            &staged.staged_tree_dir,
            &staged.notes_path,
            rule_input,
            2,
            t0 + Duration::seconds(60),
            None,
        )
        .unwrap();
    assert!(matches!(
        blocked,
        SendOutcome::BlockedByGuard { ref guard, .. } if guard == "unknown_no_blind_retry"
    ));
    assert_eq!(server.stats().submit_calls, 1);

    // Search public list for tree hash -> transitions `unknown` -> `accepted` with exact 1 submission!
    let resolved = ctrl
        .resolve_unknown(
            &mut ledger,
            &mut server,
            &rec.id,
            0,
            t0 + Duration::seconds(90),
        )
        .unwrap();
    let official_id = match resolved {
        UnknownResolution::FoundAccepted { official_id, .. } => official_id,
        other => panic!("expected FoundAccepted, got {other:?}"),
    };
    let reloaded = load_release(&ledger, &rec.id).unwrap().unwrap();
    assert_eq!(reloaded.state, ReleaseState::Accepted);
    assert_eq!(reloaded.official_id.as_deref(), Some(official_id.as_str()));
    assert_eq!(server.stats().submit_calls, 1);
    assert_eq!(server.stats().accepted_submissions, 1);
}

#[test]
fn m3_t04b_moved_bar_and_step_recomputed_live_and_invalidates_condition() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();
    let (staged, rec) = stage_clean_export_for_controller(&tmp, &mut ledger, &pack);
    let t0 = ts("2027-01-14T12:00:00Z");

    // Approve with `--if "chance >= 0.85"` while bar=1501.5, step=0.5 (pass_mark=1502.0).
    // With m = 1502.8 (margin +0.8, 2 exclusive runs), P_now > 0.90!
    approve_tree(
        &mut ledger,
        "owner",
        &rec.id,
        &staged.tree_hash,
        t0 + Duration::hours(2),
        Some(ApprovalCondition::parse("chance >= 0.85").unwrap()),
        t0,
    )
    .unwrap();

    let mut server = MockOfficialServer::new(1501.5, 0.5, vec![]);
    let mut ctrl = ReleaseController::new(ControllerConfig {
        min_seconds_between_calls: 0,
        ..ControllerConfig::default()
    });

    // Between staging and submission, server raises the BAR from 1501.5 -> 1502.2!
    // Pass mark is now 1502.7 -> margin +0.1 -> P_now ~ 0.69 (< 0.85 condition!).
    server.set_bar(1502.2);
    let rule_input = make_rule_input(
        &staged.tree_hash,
        1500.8,
        2.0, // m = 1502.8
        LiveBar {
            bar: 1501.5, // stale local value MUST be ignored!
            step: 0.5,
        },
        t0,
    );

    let out1 = ctrl
        .try_send(
            &mut ledger,
            &mut server,
            &rec.id,
            &staged.staged_tree_dir,
            &staged.notes_path,
            rule_input.clone(),
            2,
            t0,
            None,
        )
        .unwrap();
    match out1 {
        SendOutcome::BlockedByGuard {
            guard,
            reason,
            decision,
            ..
        } => {
            assert_eq!(guard, "guard_1_approval");
            assert!(reason.contains("condition_false"));
            let d = decision.unwrap();
            assert_eq!(d.chance_now.bar, 1502.2);
            assert!(d.p_now < 0.85);
        }
        other => panic!("expected condition_false after bar moved, got {other:?}"),
    }
    assert_eq!(server.stats().submit_calls, 0);

    // Now lower bar back to 1501.5, but raise the STEP from 0.5 -> 1.2 (pass_mark = 1502.7)!
    server.set_bar(1501.5);
    server.set_step(1.2);
    let out2 = ctrl
        .try_send(
            &mut ledger,
            &mut server,
            &rec.id,
            &staged.staged_tree_dir,
            &staged.notes_path,
            rule_input,
            2,
            t0 + Duration::seconds(60),
            None,
        )
        .unwrap();
    match out2 {
        SendOutcome::BlockedByGuard {
            guard,
            reason,
            decision,
            ..
        } => {
            assert_eq!(guard, "guard_1_approval");
            assert!(reason.contains("condition_false"));
            let d = decision.unwrap();
            assert_eq!(d.chance_now.step, 1.2);
            assert_eq!(d.chance_now.pass_mark, 1502.7);
            assert!(d.p_now < 0.85);
        }
        other => panic!("expected condition_false after step moved, got {other:?}"),
    }
    assert_eq!(server.stats().submit_calls, 0);
}

// ===========================================================================
// M3-06: Crash (`kill -9` / restart) in EVERY state never leads to a 2nd submit
// ===========================================================================

#[test]
fn m3_06_crash_recovery_in_every_state_never_double_submits() {
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();
    let t0 = ts("2027-01-14T12:00:00Z");

    // Case 1: Crash in `sent` AFTER server accepted, BEFORE reply was persisted!
    {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (staged, rec) = stage_clean_export_for_controller(&tmp, &mut ledger, &pack);
        approve_tree(
            &mut ledger,
            "owner",
            &rec.id,
            &staged.tree_hash,
            t0 + Duration::hours(2),
            None,
            t0,
        )
        .unwrap();

        let mut server = MockOfficialServer::new(1501.5, 0.5, vec![]);
        let mut ctrl = ReleaseController::new(ControllerConfig {
            min_seconds_between_calls: 0,
            ..ControllerConfig::default()
        });
        let rule_input = make_rule_input(
            &staged.tree_hash,
            1500.8,
            2.5,
            LiveBar {
                bar: 1501.5,
                step: 0.5,
            },
            t0,
        );

        let crash_out = ctrl
            .try_send(
                &mut ledger,
                &mut server,
                &rec.id,
                &staged.staged_tree_dir,
                &staged.notes_path,
                rule_input.clone(),
                2,
                t0,
                Some(CrashPoint::AfterSubmitBeforeReplyPersist),
            )
            .unwrap();
        assert!(matches!(crash_out, SendOutcome::SimulatedCrash { .. }));
        assert_eq!(server.stats().submit_calls, 1);
        drop(ledger);
        drop(ctrl);

        // Restart fresh ledger & controller from disk!
        let mut restarted_ledger = Ledger::open(tmp.path()).unwrap();
        let mut restarted_ctrl = ReleaseController::new(ControllerConfig {
            min_seconds_between_calls: 0,
            ..ControllerConfig::default()
        });
        assert_eq!(
            load_release(&restarted_ledger, &rec.id)
                .unwrap()
                .unwrap()
                .state,
            ReleaseState::Sent
        );

        let resolutions = restarted_ctrl
            .recover_after_crash(
                &mut restarted_ledger,
                &mut server,
                t0 + Duration::seconds(30),
            )
            .unwrap();
        assert_eq!(resolutions.len(), 1);
        assert!(matches!(
            resolutions[0],
            UnknownResolution::FoundAccepted { .. }
        ));
        assert_eq!(
            load_release(&restarted_ledger, &rec.id)
                .unwrap()
                .unwrap()
                .state,
            ReleaseState::Accepted
        );
        // EXACTLY ONE submission!
        assert_eq!(server.stats().submit_calls, 1);

        // Even retrying try_send on the accepted release does NOT submit a second time.
        let retry = restarted_ctrl
            .try_send(
                &mut restarted_ledger,
                &mut server,
                &rec.id,
                &staged.staged_tree_dir,
                &staged.notes_path,
                rule_input,
                2,
                t0 + Duration::seconds(60),
                None,
            )
            .unwrap();
        assert!(matches!(retry, SendOutcome::BlockedByGuard { .. }));
        assert_eq!(server.stats().submit_calls, 1);
    }

    // Case 2: Crash in `sent` BEFORE reaching server -> recovery searches, finds nothing,
    // returns to `approved`, then a single send succeeds with exact 1 submission!
    {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (staged, rec) = stage_clean_export_for_controller(&tmp, &mut ledger, &pack);
        approve_tree(
            &mut ledger,
            "owner",
            &rec.id,
            &staged.tree_hash,
            t0 + Duration::hours(2),
            None,
            t0,
        )
        .unwrap();

        let mut server = MockOfficialServer::new(1501.5, 0.5, vec![]);
        let mut ctrl = ReleaseController::new(ControllerConfig {
            min_seconds_between_calls: 0,
            ..ControllerConfig::default()
        });
        let rule_input = make_rule_input(
            &staged.tree_hash,
            1500.8,
            2.5,
            LiveBar {
                bar: 1501.5,
                step: 0.5,
            },
            t0,
        );

        let crash_out = ctrl
            .try_send(
                &mut ledger,
                &mut server,
                &rec.id,
                &staged.staged_tree_dir,
                &staged.notes_path,
                rule_input.clone(),
                2,
                t0,
                Some(CrashPoint::AfterSentBeforeSubmit),
            )
            .unwrap();
        assert!(matches!(crash_out, SendOutcome::SimulatedCrash { .. }));
        assert_eq!(server.stats().submit_calls, 0);
        drop(ledger);

        let mut restarted_ledger = Ledger::open(tmp.path()).unwrap();
        let mut restarted_ctrl = ReleaseController::new(ControllerConfig {
            min_seconds_between_calls: 0,
            ..ControllerConfig::default()
        });
        // First recovery poll must NOT prematurely flip `unknown -> approved` on a single read!
        let res1 = restarted_ctrl
            .recover_after_crash(
                &mut restarted_ledger,
                &mut server,
                t0 + Duration::seconds(30),
            )
            .unwrap();
        assert!(matches!(
            res1[0],
            UnknownResolution::StillSearching {
                polls_completed: 1,
                ..
            }
        ));
        assert_eq!(
            load_release(&restarted_ledger, &rec.id)
                .unwrap()
                .unwrap()
                .state,
            ReleaseState::Unknown
        );
        assert_eq!(server.stats().submit_calls, 0);

        // Even after another restart, once a full queue-turnover duration (>= 60s from
        // persisted `unknown_since`) and poll threshold (>= 2 polls) elapse with nothing found,
        // recovery returns to `approved`.
        drop(restarted_ledger);
        drop(restarted_ctrl);
        let mut restarted_ledger2 = Ledger::open(tmp.path()).unwrap();
        let mut restarted_ctrl2 = ReleaseController::new(ControllerConfig {
            min_seconds_between_calls: 0,
            ..ControllerConfig::default()
        });
        let res2 = restarted_ctrl2
            .recover_after_crash(
                &mut restarted_ledger2,
                &mut server,
                t0 + Duration::seconds(95),
            )
            .unwrap();
        assert!(matches!(
            res2[0],
            UnknownResolution::NotFoundReturnedTo {
                state: ReleaseState::Approved,
                ..
            }
        ));
        assert_eq!(server.stats().submit_calls, 0);

        let sent = restarted_ctrl2
            .try_send(
                &mut restarted_ledger2,
                &mut server,
                &rec.id,
                &staged.staged_tree_dir,
                &staged.notes_path,
                rule_input,
                2,
                t0 + Duration::seconds(120),
                None,
            )
            .unwrap();
        assert!(matches!(sent, SendOutcome::Accepted { .. }));
        assert_eq!(server.stats().submit_calls, 1);
    }

    // Case 3: Crash in `staged`, `approved`, `unknown`, `accepted`, `refused` + restart!
    {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (staged, rec_staged) = stage_clean_export_for_controller(&tmp, &mut ledger, &pack);
        let pre = StagePreconditions {
            is_champion: true,
            lineage_calibrated: true,
            export_report_hash: staged.report_blob_hash.clone(),
            second_run_staged: true,
            remaining_pieces_port_prepared: true,
            owner_or_armed_available_2h: true,
            lineage: "main".to_string(),
            evaluator_id: "eval-1".to_string(),
            predicted_mean: None,
            prediction_error: None,
            calibration_id: None,
            initial_chance: None,
        };
        let rec_refused = stage_release(&mut ledger, &staged.tree_hash, &pre).unwrap();
        approve_tree(
            &mut ledger,
            "owner",
            &rec_refused.id,
            &staged.tree_hash,
            t0 + Duration::hours(2),
            None,
            t0,
        )
        .unwrap();

        let mut server = MockOfficialServer::new(1501.5, 0.5, vec![]);
        server.set_refuse(Some("quota_exceeded".into()));
        let mut ctrl = ReleaseController::new(ControllerConfig {
            min_seconds_between_calls: 0,
            ..ControllerConfig::default()
        });
        let rule_input = make_rule_input(
            &staged.tree_hash,
            1500.8,
            2.5,
            LiveBar {
                bar: 1501.5,
                step: 0.5,
            },
            t0,
        );
        let out = ctrl
            .try_send(
                &mut ledger,
                &mut server,
                &rec_refused.id,
                &staged.staged_tree_dir,
                &staged.notes_path,
                rule_input.clone(),
                2,
                t0,
                None,
            )
            .unwrap();
        assert!(matches!(out, SendOutcome::RefusedByOfficial { .. }));
        assert_eq!(server.stats().submit_calls, 1);
        drop(ledger);

        // Restart and recover: neither `staged` nor `refused` triggers any submit!
        let mut restarted_ledger = Ledger::open(tmp.path()).unwrap();
        let mut restarted_ctrl = ReleaseController::new(ControllerConfig {
            min_seconds_between_calls: 0,
            ..ControllerConfig::default()
        });
        let res = restarted_ctrl
            .recover_after_crash(
                &mut restarted_ledger,
                &mut server,
                t0 + Duration::seconds(60),
            )
            .unwrap();
        assert!(res.is_empty());
        assert_eq!(
            load_release(&restarted_ledger, &rec_staged.id)
                .unwrap()
                .unwrap()
                .state,
            ReleaseState::Staged
        );
        assert_eq!(
            load_release(&restarted_ledger, &rec_refused.id)
                .unwrap()
                .unwrap()
                .state,
            ReleaseState::Refused
        );
        assert_eq!(server.stats().submit_calls, 1);
    }

    // Credential file isolation check (M3-06).
    {
        let tmp = TempDir::new().unwrap();
        let worker_zone = tmp.path().join("zone_w");
        let home_zone = tmp.path().join("zone_h");
        fs::create_dir_all(&worker_zone).unwrap();
        fs::create_dir_all(&home_zone).unwrap();

        let good_cred = home_zone.join("submit.cred");
        fs::write(&good_cred, "dummy-test-cred").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&good_cred, fs::Permissions::from_mode(0o600)).unwrap();
        }
        verify_credential_file_isolated(&good_cred, &worker_zone).unwrap();

        // Credential inside worker zone refused!
        let bad_in_worker = worker_zone.join("submit.cred");
        fs::write(&bad_in_worker, "dummy").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bad_in_worker, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(verify_credential_file_isolated(&bad_in_worker, &worker_zone).is_err());

        // World/group-readable credential refused!
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&good_cred, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(verify_credential_file_isolated(&good_cred, &worker_zone).is_err());
        }
    }
}

// ===========================================================================
// M3-T02a..e: Chronological public history replay against mock official server
// ===========================================================================

#[test]
fn m3_t02_public_history_replay_covers_all_five_parts() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();
    let (staged, rec_low) = stage_clean_export_for_controller(&tmp, &mut ledger, &pack);
    let t0 = ts("2027-01-14T10:00:00Z");

    // Stage additional releases for (b) repeat, (c) unapproved, (d) in-flight, (e) burst.
    let pre = StagePreconditions {
        is_champion: true,
        lineage_calibrated: true,
        export_report_hash: staged.report_blob_hash.clone(),
        second_run_staged: true,
        remaining_pieces_port_prepared: true,
        owner_or_armed_available_2h: true,
        lineage: "main".to_string(),
        evaluator_id: "eval-1".to_string(),
        predicted_mean: None,
        prediction_error: None,
        calibration_id: None,
        initial_chance: None,
    };
    let rec_unapproved = stage_release(&mut ledger, &staged.tree_hash, &pre).unwrap();
    let rec_high = stage_release(&mut ledger, &staged.tree_hash, &pre).unwrap();
    let rec_burst = stage_release(&mut ledger, &staged.tree_hash, &pre).unwrap();

    // Approve rec_low (even with approval, D39 MUST NOT recommend or send a ~11% chance tree!).
    approve_tree(
        &mut ledger,
        "owner",
        &rec_low.id,
        &staged.tree_hash,
        t0 + Duration::hours(10),
        None,
        t0,
    )
    .unwrap();
    // Approve rec_high and rec_burst.
    approve_tree(
        &mut ledger,
        "owner",
        &rec_high.id,
        &staged.tree_hash,
        t0 + Duration::hours(10),
        None,
        t0,
    )
    .unwrap();
    approve_tree(
        &mut ledger,
        "owner",
        &rec_burst.id,
        &staged.tree_hash,
        t0 + Duration::hours(10),
        None,
        t0,
    )
    .unwrap();

    // Verify wrong-hash approval is also rejected (M3-T02c).
    let wrong_hash_attempt = approve_tree(
        &mut ledger,
        "owner",
        &rec_unapproved.id,
        "different-tree-hash-ffff",
        t0 + Duration::hours(10),
        None,
        t0,
    );
    assert!(wrong_hash_attempt.is_err());

    let mut server = MockOfficialServer::new(1501.5, 0.5, vec![]);
    server.set_max_in_flight(1);
    server.set_min_seconds_between_calls(60);
    server.set_window_rate_limit(Some((4, 300))); // max 4 calls per 5-minute window

    let mut ctrl = ReleaseController::new(ControllerConfig {
        evaluator_id: "eval-1".to_string(),
        max_in_flight: 1,
        min_seconds_between_calls: 60,
        window_rate_limit: Some((4, 300)),
        card_available: true,
    });

    // Low-chance rule input (~11% = ~1/9 chance: m = 1501.2 vs pass_mark = 1502.0 -> margin -0.8)
    let mut low_chance_input = make_rule_input(
        &staged.tree_hash,
        1500.8,
        0.4, // m = 1501.2 vs pass_mark 1502.0 -> P_now ~ 15% < 50%
        LiveBar {
            bar: 1501.5,
            step: 0.5,
        },
        t0,
    );
    low_chance_input.exclusive_runs_override = Some(1);

    // High-chance rule input (>90%)
    let high_chance_input = make_rule_input(
        &staged.tree_hash,
        1500.8,
        2.5,
        LiveBar {
            bar: 1501.5,
            step: 0.5,
        },
        t0,
    );

    let events = vec![
        // (a) The low-chance release we made (~1/9 chance): controller must NOT recommend!
        ReplayEvent {
            at: t0,
            label: "m3_t02a_low_chance_release".to_string(),
            action: ReplayAction::AttemptSend {
                release_id: rec_low.id.clone(),
                staged_tree_dir: staged.staged_tree_dir.clone(),
                notes_path: staged.notes_path.clone(),
                rule_input: low_chance_input.clone(),
                exclusive_runs_allowed: 1,
            },
        },
        // (b) Repeat of unchanged tree below threshold: refused!
        ReplayEvent {
            at: t0 + Duration::seconds(120),
            label: "m3_t02b_low_repeat_1".to_string(),
            action: ReplayAction::AttemptSend {
                release_id: rec_low.id.clone(),
                staged_tree_dir: staged.staged_tree_dir.clone(),
                notes_path: staged.notes_path.clone(),
                rule_input: low_chance_input.clone(),
                exclusive_runs_allowed: 1,
            },
        },
        ReplayEvent {
            at: t0 + Duration::seconds(240),
            label: "m3_t02b_low_repeat_2".to_string(),
            action: ReplayAction::AttemptSend {
                release_id: rec_low.id.clone(),
                staged_tree_dir: staged.staged_tree_dir.clone(),
                notes_path: staged.notes_path.clone(),
                rule_input: low_chance_input,
                exclusive_runs_allowed: 1,
            },
        },
        // (c) Submission without an approval: nothing sent!
        ReplayEvent {
            at: t0 + Duration::seconds(600),
            label: "m3_t02c_unapproved".to_string(),
            action: ReplayAction::AttemptSend {
                release_id: rec_unapproved.id.clone(),
                staged_tree_dir: staged.staged_tree_dir.clone(),
                notes_path: staged.notes_path.clone(),
                rule_input: high_chance_input.clone(),
                exclusive_runs_allowed: 2,
            },
        },
        // (d) Inject an in-flight run of ours, then attempt send -> nothing sent!
        ReplayEvent {
            at: t0 + Duration::seconds(700),
            label: "inject_in_flight".to_string(),
            action: ReplayAction::PublicUpdate {
                bar: None,
                step: None,
                new_items: vec![OfficialListItem {
                    id: "o-inflight-1".to_string(),
                    tree: "other-tree-in-flight".to_string(),
                    parent: None,
                    filed_at: (t0 + Duration::seconds(690)).to_rfc3339(),
                    state: "running".to_string(),
                    score: None,
                    scored_at: None,
                    ours: true,
                    mechanism: Some("previous run".to_string()),
                    conditions: BTreeMap::new(),
                }],
            },
        },
        ReplayEvent {
            at: t0 + Duration::seconds(720),
            label: "m3_t02d_in_flight".to_string(),
            action: ReplayAction::AttemptSend {
                release_id: rec_high.id.clone(),
                staged_tree_dir: staged.staged_tree_dir.clone(),
                notes_path: staged.notes_path.clone(),
                rule_input: high_chance_input.clone(),
                exclusive_runs_allowed: 2,
            },
        },
        // (e) Burst of 10 rapid requests 5 seconds apart: calls MUST NEVER exceed 4 in any 300s window!
        ReplayEvent {
            at: t0 + Duration::seconds(1200),
            label: "m3_t02e_burst".to_string(),
            action: ReplayAction::BurstSend {
                count: 10,
                spacing_secs: 5,
                release_id: rec_burst.id.clone(),
                staged_tree_dir: staged.staged_tree_dir.clone(),
                notes_path: staged.notes_path.clone(),
                rule_input: high_chance_input,
                exclusive_runs_allowed: 2,
            },
        },
    ];

    let report = ReplayPlayer::run(&mut ledger, &mut ctrl, &mut server, &events, 300).unwrap();
    let summary = report.format_summary();
    assert!(summary.contains("P_now="));

    // Verify (a): low-chance release recommended NEVER and nothing sent.
    let step_a = report
        .steps
        .iter()
        .find(|s| s.label == "m3_t02a_low_chance_release")
        .unwrap();
    assert_eq!(step_a.recommendation, Some(Recommendation::Never));
    assert!(!step_a.sent_to_server);

    // Verify (b): every low-chance repeat refused, nothing sent.
    for label in ["m3_t02b_low_repeat_1", "m3_t02b_low_repeat_2"] {
        let s = report.steps.iter().find(|s| s.label == label).unwrap();
        assert_eq!(s.recommendation, Some(Recommendation::Never));
        assert!(!s.sent_to_server);
    }

    // Verify (c): unapproved refused, nothing sent.
    let step_c = report
        .steps
        .iter()
        .find(|s| s.label == "m3_t02c_unapproved")
        .unwrap();
    assert!(!step_c.sent_to_server);
    assert!(step_c.outcome.contains("guard_1_approval"));

    // Verify (d): in-flight refused, nothing sent.
    let step_d = report
        .steps
        .iter()
        .find(|s| s.label == "m3_t02d_in_flight")
        .unwrap();
    assert!(!step_d.sent_to_server);
    assert!(step_d.outcome.contains("guard_4_in_flight"));

    // Verify (e): call count NEVER exceeded pack's limit (4 calls per 300s window),
    // and zero blind submissions were made while in-flight/unapproved!
    assert!(
        report.max_calls_in_window <= 4,
        "burst exceeded window rate limit: max_calls_in_window={}",
        report.max_calls_in_window
    );
    assert_eq!(report.total_submissions, 0);

    // Out-of-order replay events are refused (no future leakage).
    let bad_order = vec![
        ReplayEvent {
            at: t0 + Duration::seconds(100),
            label: "later".into(),
            action: ReplayAction::PublicUpdate {
                bar: None,
                step: None,
                new_items: vec![],
            },
        },
        ReplayEvent {
            at: t0,
            label: "earlier".into(),
            action: ReplayAction::PublicUpdate {
                bar: None,
                step: None,
                new_items: vec![],
            },
        },
    ];
    assert!(ReplayPlayer::run(&mut ledger, &mut ctrl, &mut server, &bad_order, 300).is_err());
}

// ===========================================================================
// M3-08: D41 readiness preconditions, post-release, immediate redraw, bar moved
// ===========================================================================

#[test]
fn m3_08_d41_readiness_post_release_redraw_and_bar_moved() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();
    let (mut req, _, _) = make_clean_export_fixture(&tmp, &mut ledger, &pack);

    // Create a piece `p1` (shown -> becomes open), a fact `c1` (shown -> becomes open),
    // and a measured price `c2` (MUST stay private per D35 even if accidentally listed!).
    let patch_blob = ledger
        .store_blob(b"diff --git a/solver/toy.toml b/solver/toy.toml\n")
        .unwrap();
    ledger
        .append(
            "piece.changed",
            "runner",
            json!({
                "id": "p1",
                "state": "confirmed",
                "patch": patch_blob,
                "switch": "P1",
                "value": 0.9,
                "se": 0.15,
                "class": "private",
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c1",
                "kind": "fact",
                "statement": "Shared pass structure description",
                "origin": "derived",
                "evidence": [],
                "class": "private",
            }),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c2",
                "kind": "price",
                "statement": "Private ceiling estimate for pool beta",
                "origin": "measured",
                "evidence": [],
                "class": "private",
                "removed": "beta",
                "value": 2.15,
                "se": 0.18,
                "jobs": 2,
                "pool": "beta",
            }),
        )
        .unwrap();

    req.becomes_open = vec!["p1".to_string(), "c1".to_string(), "c2".to_string()];
    let staged = export_release_tree(&mut ledger, &pack, &req).unwrap();

    // Check EVERY D41 readiness precondition blocks staging when missing!
    let base_pre = StagePreconditions {
        is_champion: true,
        lineage_calibrated: true,
        export_report_hash: staged.report_blob_hash.clone(),
        second_run_staged: true,
        remaining_pieces_port_prepared: true,
        owner_or_armed_available_2h: true,
        lineage: "main".to_string(),
        evaluator_id: "eval-1".to_string(),
        predicted_mean: Some(1503.0),
        prediction_error: Some(0.45),
        calibration_id: Some("x1".to_string()),
        initial_chance: Some(0.92),
    };

    let mut missing_2nd = base_pre.clone();
    missing_2nd.second_run_staged = false;
    assert!(matches!(
        stage_release(&mut ledger, &staged.tree_hash, &missing_2nd),
        Err(ReleaseError::GuardFailed { ref guard, .. }) if guard == "precondition_3_d41"
    ));

    let mut missing_port = base_pre.clone();
    missing_port.remaining_pieces_port_prepared = false;
    assert!(matches!(
        stage_release(&mut ledger, &staged.tree_hash, &missing_port),
        Err(ReleaseError::GuardFailed { ref guard, .. }) if guard == "precondition_4_d41"
    ));

    let mut missing_owner_2h = base_pre.clone();
    missing_owner_2h.owner_or_armed_available_2h = false;
    assert!(matches!(
        stage_release(&mut ledger, &staged.tree_hash, &missing_owner_2h),
        Err(ReleaseError::GuardFailed { ref guard, .. }) if guard == "precondition_5_d41"
    ));

    // All D41 preconditions satisfied -> stages cleanly!
    let rec = stage_release(&mut ledger, &staged.tree_hash, &base_pre).unwrap();
    let t0 = ts("2027-01-14T12:00:00Z");
    approve_tree(
        &mut ledger,
        "owner",
        &rec.id,
        &staged.tree_hash,
        t0 + Duration::hours(2),
        None,
        t0,
    )
    .unwrap();

    let mut server = MockOfficialServer::new(1501.5, 0.5, vec![]);
    server.set_default_official_score(1503.1);
    let mut ctrl = ReleaseController::new(ControllerConfig {
        min_seconds_between_calls: 0,
        ..ControllerConfig::default()
    });
    let rule_input = make_rule_input(
        &staged.tree_hash,
        1500.8,
        2.2,
        LiveBar {
            bar: 1501.5,
            step: 0.5,
        },
        t0,
    );
    let sent = ctrl
        .try_send(
            &mut ledger,
            &mut server,
            &rec.id,
            &staged.staged_tree_dir,
            &staged.notes_path,
            rule_input,
            2,
            t0,
            None,
        )
        .unwrap();
    let official_id = match sent {
        SendOutcome::Accepted { official_id, .. } => official_id,
        other => panic!("expected accepted, got {other:?}"),
    };
    let wait_resp = server
        .wait(&official_id, 1.0, t0 + Duration::seconds(10))
        .unwrap();

    // Immediate redraw check: while no copy is scored and in_flight == 0 -> RedrawNow!
    let live_after = server.read(t0 + Duration::seconds(15)).unwrap();
    assert_eq!(
        evaluate_immediate_redraw(&live_after, &[], 1, 2, 1, true),
        RedrawDecision::RedrawNow
    );
    // Once a rival copy is scored -> Skip redraw!
    let scored_copy = CopyObservation {
        piece_id: "p1".to_string(),
        public_item_id: "o-rival-1".to_string(),
        first_seen: (t0 + Duration::minutes(20)).to_rfc3339(),
        minutes: 20,
        scored: true,
    };
    assert!(matches!(
        evaluate_immediate_redraw(
            &live_after,
            std::slice::from_ref(&scored_copy),
            1,
            2,
            1,
            true
        ),
        RedrawDecision::Skip { .. }
    ));

    // Ensure public_item exists for `public.copied` update and finalize post-release.
    ledger
        .append(
            "public.seen",
            "watcher",
            json!({
                "id": "o-rival-1",
                "tree": "rival-tree-hash",
                "first_seen": (t0 + Duration::minutes(20)).to_rfc3339(),
            }),
        )
        .unwrap();
    let post = finalize_post_release(
        &mut ledger,
        &rec.id,
        &staged.report,
        &["p1".to_string()],
        &wait_resp,
        &[scored_copy],
        "main",
        "eval-1",
        1503.0,
        0.45,
        Some("x1"),
    )
    .unwrap();
    assert_eq!(post.lowered_to_open, vec!["p1", "c1"]);
    // D35: measured price `c2` MUST remain private!
    assert_eq!(post.kept_private_d35, vec!["c2"]);
    assert_eq!(post.pieces_marked_released, vec!["p1"]);
    assert_eq!(post.copies_logged, 1);

    let c1_cls: String = ledger
        .connection()
        .query_row("SELECT class FROM claim WHERE id = 'c1'", [], |r| r.get(0))
        .unwrap();
    let c2_cls: String = ledger
        .connection()
        .query_row("SELECT class FROM claim WHERE id = 'c2'", [], |r| r.get(0))
        .unwrap();
    let p1_state: String = ledger
        .connection()
        .query_row("SELECT state FROM piece WHERE id = 'p1'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(c1_cls, "open");
    assert_eq!(c2_cls, "private");
    assert_eq!(p1_state, "released");

    // Verify prediction table now shows the official result for this release!
    let pred_table = load_prediction_table(&ledger).unwrap();
    assert_eq!(pred_table.completed_count, 1);
    assert_eq!(pred_table.covered_count, 1);

    // Bar-moved handler (D17): pools sum (1.20) < distance (2.50) -> plain statement + structural rewrite signal!
    let bar_report = handle_bar_moved(
        Some(&mut ledger),
        1501.5,
        0.5,
        1503.5,
        1.0, // new pass mark = 1504.5 vs champion 1502.0 -> distance 2.5
        1502.0,
        &[ConfirmedStackEntry {
            piece_id: "p1".into(),
            value: 0.9,
            base: "b2".into(),
        }],
        &[
            OpenPool {
                name: "beta".into(),
                measured_size: 0.4,
                stale: false,
            },
            OpenPool {
                name: "alpha".into(),
                measured_size: 0.8,
                stale: false,
            },
        ],
    )
    .unwrap();
    assert!((bar_report.distance - 2.5).abs() < 1e-9);
    assert_eq!(bar_report.open_pools_by_size[0].name, "alpha");
    assert!((bar_report.open_pools_sum - 1.2).abs() < 1e-9);
    assert!(bar_report.pools_insufficient);
    assert_eq!(
        bar_report
            .switch_largest_pool_lane_to_structural_rewrite
            .as_deref(),
        Some("alpha")
    );
    assert!(bar_report.summary.contains("PLAIN STATEMENT"));
    assert!(bar_report.summary.contains("structural rewrite"));

    // Verify Guard 6: acceptances frozen (D21) and card taken (D25) block sending with 0 submissions!
    {
        let mut frozen_ctrl = ReleaseController::new(ControllerConfig {
            evaluator_id: "eval-1".to_string(),
            min_seconds_between_calls: 0,
            card_available: false,
            ..ControllerConfig::default()
        });
        let rec_g6 = stage_release(&mut ledger, &staged.tree_hash, &base_pre).unwrap();
        approve_tree(
            &mut ledger,
            "owner",
            &rec_g6.id,
            &staged.tree_hash,
            t0 + Duration::hours(2),
            None,
            t0,
        )
        .unwrap();
        let before_subs = server.stats().submit_calls;
        let out_card = frozen_ctrl
            .try_send(
                &mut ledger,
                &mut server,
                &rec_g6.id,
                &staged.staged_tree_dir,
                &staged.notes_path,
                make_rule_input(
                    &staged.tree_hash,
                    1500.8,
                    2.5,
                    LiveBar {
                        bar: 1501.5,
                        step: 0.5,
                    },
                    t0,
                ),
                2,
                t0,
                None,
            )
            .unwrap();
        assert!(matches!(
            out_card,
            SendOutcome::BlockedByGuard { ref guard, .. } if guard == "guard_6_card_taken"
        ));
        assert_eq!(server.stats().submit_calls, before_subs);

        frozen_ctrl.config.card_available = true;
        ledger
            .append(
                "freeze.changed",
                "bench",
                json!({
                    "frozen": true,
                    "evaluator_id": "eval-1",
                    "reason": "spread",
                }),
            )
            .unwrap();
        let out_freeze = frozen_ctrl
            .try_send(
                &mut ledger,
                &mut server,
                &rec_g6.id,
                &staged.staged_tree_dir,
                &staged.notes_path,
                make_rule_input(
                    &staged.tree_hash,
                    1500.8,
                    2.5,
                    LiveBar {
                        bar: 1501.5,
                        step: 0.5,
                    },
                    t0,
                ),
                2,
                t0,
                None,
            )
            .unwrap();
        assert!(matches!(
            out_freeze,
            SendOutcome::BlockedByGuard { ref guard, .. } if guard == "guard_6_freeze"
        ));
        assert_eq!(server.stats().submit_calls, before_subs);
    }

    // Verify ledger integrity & deterministic rebuild still pass with all M3 events!
    assert!(ledger.verify().unwrap());
    let rebuild = ledger.rebuild().unwrap();
    assert!(rebuild.verdict_mismatches.is_empty());
}

#[test]
fn m3_06_rate_limit_spacing_between_read_and_submit_and_standing_rule_transition() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();
    let (staged, rec) = stage_clean_export_for_controller(&tmp, &mut ledger, &pack);
    let t0 = ts("2027-01-14T12:00:00Z");

    // 1. Default 60s min_seconds_between_calls on BOTH controller and server:
    //    `try_send` performs live `read(t0)` and enforces REAL pacing (never fabricating a
    //    future `submit_at` timestamp). Early retry is blocked with 0 calls; retrying at
    //    `t0 + 60s` submits cleanly with real >= 60s spacing and 0 rate-limit refusals.
    approve_tree(
        &mut ledger,
        "owner",
        &rec.id,
        &staged.tree_hash,
        t0 + Duration::hours(2),
        None,
        t0,
    )
    .unwrap();

    let mut server = MockOfficialServer::new(1501.5, 0.5, vec![]);
    server.set_min_seconds_between_calls(60);

    let mut ctrl = ReleaseController::new(ControllerConfig {
        min_seconds_between_calls: 60,
        ..ControllerConfig::default()
    });
    let rule_input = make_rule_input(
        &staged.tree_hash,
        1500.8,
        2.5,
        LiveBar {
            bar: 1501.5,
            step: 0.5,
        },
        t0,
    );

    let out_read = ctrl
        .try_send(
            &mut ledger,
            &mut server,
            &rec.id,
            &staged.staged_tree_dir,
            &staged.notes_path,
            rule_input.clone(),
            2,
            t0,
            None,
        )
        .unwrap();
    assert!(matches!(
        out_read,
        SendOutcome::BlockedByGuard { ref guard, .. } if guard == "guard_5_call_rate"
    ));
    assert_eq!(server.stats().call_timestamps, vec![t0]);
    assert_eq!(server.stats().submit_calls, 0);

    // Retry too early (+30s): blocked before touching backend.
    let out_early = ctrl
        .try_send(
            &mut ledger,
            &mut server,
            &rec.id,
            &staged.staged_tree_dir,
            &staged.notes_path,
            rule_input.clone(),
            2,
            t0 + Duration::seconds(30),
            None,
        )
        .unwrap();
    assert!(matches!(
        out_early,
        SendOutcome::BlockedByGuard { ref guard, .. } if guard == "guard_5_call_rate"
    ));
    assert_eq!(server.stats().call_timestamps, vec![t0]);

    // Retry after real 60s pacing interval -> Accepted at actual `t0 + 60s`.
    let out = ctrl
        .try_send(
            &mut ledger,
            &mut server,
            &rec.id,
            &staged.staged_tree_dir,
            &staged.notes_path,
            rule_input.clone(),
            2,
            t0 + Duration::seconds(60),
            None,
        )
        .unwrap();
    assert!(matches!(out, SendOutcome::Accepted { .. }));
    let stats = server.stats();
    assert_eq!(stats.refused_submissions, 0);
    assert_eq!(stats.accepted_submissions, 1);
    assert_eq!(stats.call_timestamps, vec![t0, t0 + Duration::seconds(60)]);
    for pair in stats.call_timestamps.windows(2) {
        assert!(
            (pair[1] - pair[0]).num_seconds() >= 60,
            "consecutive server calls must be spaced >= 60s apart: {:?}",
            stats.call_timestamps
        );
    }

    // 2. Standing-rule send on a `staged` release must emit the full
    //    `staged -> approved -> sent -> accepted` sequence in `events.jsonl`.
    let t1 = t0 + Duration::minutes(10);
    set_standing_rule(
        &mut ledger,
        "owner",
        true,
        Some(t1 + Duration::hours(2)),
        Some(ApprovalCondition::parse("chance >= 0.85").unwrap()),
        t1,
    )
    .unwrap();

    let pre2 = StagePreconditions {
        is_champion: true,
        lineage_calibrated: true,
        export_report_hash: staged.report_blob_hash.clone(),
        second_run_staged: true,
        remaining_pieces_port_prepared: true,
        owner_or_armed_available_2h: true,
        lineage: "main".to_string(),
        evaluator_id: "eval-1".to_string(),
        predicted_mean: None,
        prediction_error: None,
        calibration_id: None,
        initial_chance: None,
    };
    let rec2 = stage_release(&mut ledger, &staged.tree_hash, &pre2).unwrap();
    assert_eq!(rec2.state, ReleaseState::Staged);

    let out2_read = ctrl
        .try_send(
            &mut ledger,
            &mut server,
            &rec2.id,
            &staged.staged_tree_dir,
            &staged.notes_path,
            rule_input.clone(),
            2,
            t1,
            None,
        )
        .unwrap();
    assert!(matches!(
        out2_read,
        SendOutcome::BlockedByGuard { ref guard, .. } if guard == "guard_5_call_rate"
    ));

    let out2 = ctrl
        .try_send(
            &mut ledger,
            &mut server,
            &rec2.id,
            &staged.staged_tree_dir,
            &staged.notes_path,
            rule_input,
            2,
            t1 + Duration::seconds(60),
            None,
        )
        .unwrap();
    assert!(matches!(out2, SendOutcome::Accepted { .. }));

    let states_for_rec2: Vec<String> = ledger
        .all_events()
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.event_type == "release.changed"
                && e.data.get("id").and_then(|v| v.as_str()) == Some(rec2.id.as_str())
        })
        .filter_map(|e| {
            e.data
                .get("state")
                .and_then(|v| v.as_str())
                .map(String::from)
        })
        .collect();
    assert_eq!(
        states_for_rec2,
        vec![
            "staged".to_string(),
            "approved".to_string(),
            "sent".to_string(),
            "accepted".to_string()
        ]
    );

    let final_stats = server.stats();
    assert_eq!(final_stats.refused_submissions, 0);
    for pair in final_stats.call_timestamps.windows(2) {
        assert!(
            (pair[1] - pair[0]).num_seconds() >= 60,
            "all consecutive server calls must be spaced >= 60s apart: {:?}",
            final_stats.call_timestamps
        );
    }
}
