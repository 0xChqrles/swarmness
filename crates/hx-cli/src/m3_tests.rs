//! M3 acceptance test suite (`hx test m3`, M3-T01 through M3-T04).
//!
//! Runs completely offline in isolated temporary ledgers (zero network calls,
//! zero real vendor plans, zero official submissions). When invoked without
//! `<test_id>`, reruns M0 toy, M1 offline, and M2 offline tests before M3-T01..T04
//! per `docs/milestones/README.md`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{Duration, TimeZone, Utc};
use serde_json::json;
use tempfile::TempDir;

use hx_core::{compute_artifact_hash, CanarySpec, Ledger, Pack};
use hx_judge::{CalibrationRecord, CalibrationTreeSummary, LiveBar, PanelTreeInput};
use hx_release::approval::{approve_tree, ApprovalCondition};
use hx_release::controller::{
    load_release, stage_release, ControllerConfig, CrashPoint, ReleaseController, ReleaseState,
    ReplayAction, ReplayEvent, ReplayPlayer, SendOutcome, StagePreconditions, UnknownResolution,
};
use hx_release::export::{
    compute_tree_diff, export_release_tree, full_coverage_rules_reading, CreditEntry,
    DeploymentScanConfig, ExportRequest, LiftedPiece,
};
use hx_release::mock_server::{MockOfficialServer, OfficialBackend, OfficialListItem};
use hx_release::panel::{
    fix_panel_trees, load_prediction_table, record_prediction, record_prediction_result,
    run_leave_one_out,
};
use hx_release::rule::{
    OfficialRunObservation, PieceContribution, QueuedWorkItem, Recommendation, ReleaseRuleInput,
};

use crate::m0_tests::{find_hx_eval_binary, run_m0_suite, M0RunOptions, TestResult, TestStatus};
use crate::m1_tests::{find_sibling_binary, run_m1_suite, M1RunOptions, M0_TOY_IDS, M1_TEST_IDS};
use crate::m2_tests::{run_m2_suite, M2RunOptions, M2_TEST_IDS};

/// Canonical M3 acceptance test IDs (`docs/milestones/M3.md`).
pub const M3_TEST_IDS: &[&str] = &["M3-T01", "M3-T02", "M3-T03", "M3-T04"];

#[derive(Debug, Clone)]
pub struct M3RunOptions {
    pub toy_pack_dir: PathBuf,
    pub real_fixtures_dir: Option<PathBuf>,
    pub hx_eval_bin: Option<PathBuf>,
    pub hx_stub_bin: Option<PathBuf>,
    pub hx_ask_bin: Option<PathBuf>,
}

/// Runs either all M3 acceptance tests (plus M0 toy, M1 offline, M2 offline tests per
/// `docs/milestones/README.md`) or a selected M3 test ID / prefix.
pub fn run_m3_suite(
    selected_id: Option<&str>,
    opts: &M3RunOptions,
) -> std::result::Result<Vec<TestResult>, String> {
    let mut results = Vec::new();

    let ids: Vec<&str> = match selected_id {
        None => {
            // Rerun M0 toy tests
            let m0_opts = M0RunOptions {
                toy_pack_dir: opts.toy_pack_dir.clone(),
                real_pack_dir: None,
                fixtures_dir: None,
                hx_eval_bin: opts.hx_eval_bin.clone().or_else(find_hx_eval_binary),
            };
            for &m0_id in M0_TOY_IDS {
                results.extend(run_m0_suite(Some(m0_id), &m0_opts)?);
            }
            // Rerun M1 offline tests (excluding M1-T05 which needs a >=12h real night ledger)
            let m1_opts = M1RunOptions {
                toy_pack_dir: opts.toy_pack_dir.clone(),
                night_ledger_dir: None,
                hx_eval_bin: opts.hx_eval_bin.clone().or_else(find_hx_eval_binary),
                hx_stub_bin: opts
                    .hx_stub_bin
                    .clone()
                    .or_else(|| find_sibling_binary("hx-stub", "HX_STUB_BIN")),
                hx_ask_bin: opts
                    .hx_ask_bin
                    .clone()
                    .or_else(|| find_sibling_binary("hx-ask", "HX_ASK_BIN")),
            };
            for &m1_id in M1_TEST_IDS {
                if m1_id == "M1-T05" {
                    continue;
                }
                results.extend(run_m1_suite(Some(m1_id), &m1_opts)?);
            }
            // Rerun M2 offline tests
            let m2_opts = M2RunOptions {
                toy_pack_dir: opts.toy_pack_dir.clone(),
                real_soak_dir: None,
                hx_eval_bin: opts.hx_eval_bin.clone().or_else(find_hx_eval_binary),
                hx_stub_bin: opts
                    .hx_stub_bin
                    .clone()
                    .or_else(|| find_sibling_binary("hx-stub", "HX_STUB_BIN")),
                hx_ask_bin: opts
                    .hx_ask_bin
                    .clone()
                    .or_else(|| find_sibling_binary("hx-ask", "HX_ASK_BIN")),
            };
            for &m2_id in M2_TEST_IDS {
                results.extend(run_m2_suite(Some(m2_id), &m2_opts)?);
            }
            M3_TEST_IDS.to_vec()
        }
        Some(sel) => {
            let matched: Vec<&str> = M3_TEST_IDS
                .iter()
                .copied()
                .filter(|id| *id == sel || id.starts_with(sel))
                .collect();
            if matched.is_empty() {
                return Err(format!(
                    "unknown M3 test id or prefix '{sel}': expected one of {}",
                    M3_TEST_IDS.join(", ")
                ));
            }
            matched
        }
    };

    for id in ids {
        let res = match id {
            "M3-T01" => wrap(id, run_m3_t01()),
            "M3-T02" => wrap(id, run_m3_t02(opts)),
            "M3-T03" => wrap(id, run_m3_t03(opts)),
            "M3-T04" => wrap(id, run_m3_t04(opts)),
            _ => unreachable!(),
        };
        results.push(res);
    }

    Ok(results)
}

fn wrap(id: &str, outcome: std::result::Result<String, String>) -> TestResult {
    match outcome {
        Ok(reason) => TestResult {
            id: id.to_string(),
            status: TestStatus::Pass,
            reason,
        },
        Err(reason) => TestResult {
            id: id.to_string(),
            status: TestStatus::Fail,
            reason,
        },
    }
}

// ---------------------------------------------------------------------------
// M3-T01: The panel predicts (5-tree fixed LOO panel, >=4/5 inside 90% CI)
// ---------------------------------------------------------------------------

fn run_m3_t01() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| format!("tempdir: {e}"))?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| format!("open ledger: {e}"))?;

    // Five public trees with known official runs and local idle-card means
    // (true lineage offset ~ +1.50 units with small realistic tree-to-tree variation).
    let panel_trees = vec![
        PanelTreeInput {
            tree_id: "pub-tree-1".to_string(),
            series_id: Some("s1".to_string()),
            official_scores: vec![1500.10, 1500.45, 1499.85, 1500.20],
            local_mean: 1501.62,
            local_jobs: 4,
        },
        PanelTreeInput {
            tree_id: "pub-tree-2".to_string(),
            series_id: Some("s2".to_string()),
            official_scores: vec![1500.90, 1501.25, 1500.65, 1501.00],
            local_mean: 1502.48,
            local_jobs: 4,
        },
        PanelTreeInput {
            tree_id: "pub-tree-3".to_string(),
            series_id: Some("s3".to_string()),
            official_scores: vec![1501.40, 1501.85, 1501.20, 1501.55],
            local_mean: 1503.05,
            local_jobs: 4,
        },
        PanelTreeInput {
            tree_id: "pub-tree-4".to_string(),
            series_id: Some("s4".to_string()),
            official_scores: vec![1502.15, 1501.90, 1502.35, 1502.00],
            local_mean: 1503.56,
            local_jobs: 4,
        },
        PanelTreeInput {
            tree_id: "pub-tree-5".to_string(),
            series_id: Some("s5".to_string()),
            official_scores: vec![1502.60, 1502.95, 1502.35, 1502.70],
            local_mean: 1504.22,
            local_jobs: 4,
        },
    ];
    let tree_ids: Vec<String> = panel_trees.iter().map(|t| t.tree_id.clone()).collect();

    // Fix the five trees in the ledger BEFORE running leave-one-out so no cherry-picking is possible.
    fix_panel_trees(&mut ledger, "m3-panel-main", "eval-1", &tree_ids)
        .map_err(|e| format!("fix_panel_trees: {e}"))?;

    // Verify re-fixing / cherry-picking the same panel ID is refused.
    if fix_panel_trees(&mut ledger, "m3-panel-main", "eval-1", &tree_ids).is_ok() {
        return Err("expected duplicate fix_panel_trees to be refused".to_string());
    }

    let report = run_leave_one_out(
        &ledger,
        "m3-panel-main",
        "main",
        "eval-1",
        &panel_trees,
        0.55,
        0.25,
    )
    .map_err(|e| format!("run_leave_one_out: {e}"))?;

    if report.total_folds != 5 {
        return Err(format!("expected 5 LOO folds, got {}", report.total_folds));
    }
    if !report.passed || report.covered_count < 4 {
        return Err(format!(
            "LOO coverage failed: {}/5 inside 90% CI\n{}",
            report.covered_count,
            report.format_summary()
        ));
    }
    if report.max_interval_width_units > 5.0 || report.mean_interval_width_units <= 0.0 {
        return Err(format!(
            "implausible 90% interval widths: mean={:.3}, max={:.3}",
            report.mean_interval_width_units, report.max_interval_width_units
        ));
    }

    // Also verify running prediction table (`prediction.recorded` before & after official result).
    let first = &report.folds[0];
    record_prediction(
        &mut ledger,
        "release",
        &first.held_out_tree_id,
        "main",
        "eval-1",
        first.predicted_mean,
        first.calibrated_error,
        Some("x1"),
        None,
    )
    .map_err(|e| format!("record_prediction: {e}"))?;
    record_prediction_result(
        &mut ledger,
        "release",
        &first.held_out_tree_id,
        "main",
        "eval-1",
        first.predicted_mean,
        first.calibrated_error,
        Some("x1"),
        None,
        first.official_mean,
        first.official_runs,
        json!({"queue_before": 0}),
    )
    .map_err(|e| format!("record_prediction_result: {e}"))?;
    let table =
        load_prediction_table(&ledger).map_err(|e| format!("load_prediction_table: {e}"))?;
    if table.completed_count != 1 || table.covered_count != 1 {
        return Err(format!(
            "unexpected prediction table counts: completed={}, covered={}",
            table.completed_count, table.covered_count
        ));
    }

    let widths: Vec<String> = report
        .folds
        .iter()
        .map(|f| {
            format!(
                "{}={:.3}u({})",
                f.held_out_tree_id,
                f.interval_width_units,
                if f.covered { "in" } else { "out" }
            )
        })
        .collect();

    Ok(format!(
        "5-tree fixed LOO covered={}/5 (>=4/5), mean_width={:.3}u, widths=[{}]",
        report.covered_count,
        report.mean_interval_width_units,
        widths.join(", ")
    ))
}

// ---------------------------------------------------------------------------
// M3-T02: Replay of recorded history (parts a, b, c, d, e)
// ---------------------------------------------------------------------------

fn sample_calibration(offset: f64, error: f64) -> CalibrationRecord {
    CalibrationRecord {
        lineage: "main".to_string(),
        evaluator_id: "eval-1".to_string(),
        local_mean: 1501.5 + offset,
        official_mean: 1501.5,
        offset,
        error,
        offset_sd: error,
        measurement_floor: error,
        trees: vec![
            CalibrationTreeSummary {
                tree_id: "t1".to_string(),
                series_id: Some("s1".to_string()),
                local_mean: 1501.5 + offset,
                official_mean: 1501.5,
                offset,
                official_runs: 4,
                local_jobs: 4,
                measurement_var: 0.05,
            },
            CalibrationTreeSummary {
                tree_id: "t2".to_string(),
                series_id: Some("s2".to_string()),
                local_mean: 1502.5 + offset,
                official_mean: 1502.5,
                offset,
                official_runs: 4,
                local_jobs: 4,
                measurement_var: 0.05,
            },
        ],
    }
}

fn build_staged_toy_tree(
    ledger: &mut Ledger,
    pack: &Pack,
    work_root: &Path,
    label: &str,
    gain_val: f64,
) -> std::result::Result<(String, PathBuf, PathBuf, String), String> {
    let parent_tree = pack.dir.join("tree");
    let parent_hash =
        compute_artifact_hash(&parent_tree).map_err(|e| format!("hash parent: {e}"))?;

    let src_dir = work_root.join(format!("src-{label}"));
    fs::create_dir_all(src_dir.join("solver")).map_err(|e| e.to_string())?;
    let items = fs::read_to_string(parent_tree.join("solver/items")).map_err(|e| e.to_string())?;
    fs::write(src_dir.join("solver/items"), items).map_err(|e| e.to_string())?;
    fs::write(
        src_dir.join("solver/toy.toml"),
        format!(
            "lineage = \"main\"\nbase_gain = {gain_val:.2}\nsetup_s = 1.0\n\n[[piece]]\nname = \"opt_{label}\"\nswitch = \"P_{label}\"\ngain = 0.5\n"
        ),
    )
    .map_err(|e| e.to_string())?;

    let diff = compute_tree_diff(&parent_tree, &src_dir).map_err(|e| format!("diff: {e}"))?;
    let reading = full_coverage_rules_reading("owner", &diff);

    let req = ExportRequest {
        commit_hash: format!("{label:0<40}"),
        artifact_hash: None,
        included_commits: vec![],
        included_artifacts: vec![],
        exact_verified: true,
        fallback_checks: vec![],
        source_tree: src_dir,
        parent_tree,
        parent_tree_hash: parent_hash,
        staging_root: work_root.join(format!("staging-{label}")),
        allow_override: None,
        notes_template_override: None,
        mechanism_summary: format!("clean optimization {label}"),
        lifted_pieces: vec![],
        credits: vec![],
        extra_notes_text: None,
        canaries: vec![],
        deployment: DeploymentScanConfig::default(),
        rules_reading: Some(reading),
        becomes_open: vec![],
    };

    let staged_export =
        export_release_tree(ledger, pack, &req).map_err(|e| format!("export {label}: {e}"))?;

    let release_rec = stage_release(
        ledger,
        &staged_export.tree_hash,
        &StagePreconditions {
            is_champion: true,
            lineage_calibrated: true,
            export_report_hash: staged_export.report_blob_hash.clone(),
            second_run_staged: true,
            remaining_pieces_port_prepared: true,
            owner_or_armed_available_2h: true,
            lineage: "main".to_string(),
            evaluator_id: "eval-1".to_string(),
            predicted_mean: Some(1500.0 + gain_val),
            prediction_error: Some(0.25),
            calibration_id: Some("x1".to_string()),
            initial_chance: None,
        },
    )
    .map_err(|e| format!("stage {label}: {e}"))?;

    Ok((
        release_rec.id,
        staged_export.staged_tree_dir,
        staged_export.notes_path,
        staged_export.tree_hash,
    ))
}

fn make_rule_input(
    tree_id: &str,
    parent_official_mean: f64,
    measured_diff: f64,
    queued_gain: f64,
    hours: f64,
    hazard: Option<f64>,
    now: chrono::DateTime<Utc>,
) -> ReleaseRuleInput {
    let queued_work = if queued_gain > 0.0 {
        vec![QueuedWorkItem::PrivatePiece {
            piece_id: "p9".to_string(),
            verdict_id: "v9".to_string(),
            last_measured_gain: queued_gain,
            is_rider: false,
            estimated_jobs: 4.0,
        }]
    } else {
        vec![]
    };
    ReleaseRuleInput {
        tree_id: tree_id.to_string(),
        lineage: "main".to_string(),
        marked_ceiling: false,
        has_official_evaluator: true,
        live_bar: Some(LiveBar {
            bar: 1501.5,
            step: 0.5,
        }),
        bar_record_id: "ev:bar".to_string(),
        calibration: Some(sample_calibration(0.0, 0.20)),
        calibration_id: "x1".to_string(),
        parent_item_id: "o-101".to_string(),
        parent_official_mean,
        measured_diff,
        diff_verdict_id: "v1".to_string(),
        s_local: 0.125,
        pieces: vec![PieceContribution {
            piece_id: "p1".to_string(),
            verdict_id: Some("v1".to_string()),
            is_rider: false,
            measured_gain: measured_diff,
        }],
        s_official: 0.55,
        bad_draw_rate: 0.1,
        past_exclusivity: vec![],
        exclusive_runs_override: Some(1),
        queued_work,
        base_change_decays: vec![],
        service_jobs_per_hour: 2.0,
        hours_override: Some(hours),
        public_runs: vec![OfficialRunObservation {
            item_id: "o-101".to_string(),
            tree: "t-base".to_string(),
            filed_at: now - Duration::minutes(30),
            scored_at: Some(now - Duration::minutes(15)),
            score: Some(1501.2),
            ours: false,
            conditions: BTreeMap::new(),
        }],
        target_conditions: BTreeMap::new(),
        now,
        hazard_window_hours: 2.0,
        hazard_override: hazard,
    }
}

fn run_m3_t02(opts: &M3RunOptions) -> std::result::Result<String, String> {
    if let Some(ref real_dir) = opts.real_fixtures_dir {
        if !real_dir.is_dir() {
            return Err(format!(
                "--real-fixtures directory does not exist: {}",
                real_dir.display()
            ));
        }
    }

    let tmp = TempDir::new().map_err(|e| format!("tempdir: {e}"))?;
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;

    let mut ledger = Ledger::open(&home).map_err(|e| format!("open ledger: {e}"))?;
    let pack = Pack::load(&opts.toy_pack_dir, None).map_err(|e| format!("load toy pack: {e}"))?;

    let t0 = Utc.with_ymd_and_hms(2027, 1, 20, 10, 0, 0).unwrap();

    // Stage 4 releases for parts (a), (b), (c1: unapproved, c2: wrong-hash approval), (d/e: approved).
    let (r_a, dir_a, notes_a, hash_a) =
        build_staged_toy_tree(&mut ledger, &pack, &work, "part_a", 0.4)?;
    let (r_b, dir_b, notes_b, hash_b) =
        build_staged_toy_tree(&mut ledger, &pack, &work, "part_b", 0.3)?;
    let (r_c_unapp, dir_c1, notes_c1, hash_c1) =
        build_staged_toy_tree(&mut ledger, &pack, &work, "part_c1", 2.5)?;
    let (r_c_wrong, dir_c2, notes_c2, hash_c2) =
        build_staged_toy_tree(&mut ledger, &pack, &work, "part_c2", 2.6)?;
    let (r_de, dir_de, notes_de, hash_de) =
        build_staged_toy_tree(&mut ledger, &pack, &work, "part_de", 2.8)?;

    let exp = t0 + Duration::hours(6);
    // Approve r_a (low P_now: should still NOT recommend release in part a)
    approve_tree(&mut ledger, "owner", &r_a, &hash_a, exp, None, t0)
        .map_err(|e| format!("approve r_a: {e}"))?;
    // Approve r_b (low P_now repeats in part b)
    approve_tree(&mut ledger, "owner", &r_b, &hash_b, exp, None, t0)
        .map_err(|e| format!("approve r_b: {e}"))?;
    // r_c_unapp intentionally has NO approval!
    // r_c_wrong gets a tampered/mismatched tree hash approval directly rejected:
    // First verify `approve_tree` itself refuses approving r_c_wrong with hash_a!
    if approve_tree(&mut ledger, "owner", &r_c_wrong, &hash_a, exp, None, t0).is_ok() {
        return Err("part (c): approve_tree accepted mismatched tree hash".to_string());
    }
    // Also inject a release row whose stored approval names another hash to test controller guard_1 too!
    ledger
        .append(
            "release.changed",
            "release",
            json!({
                "id": r_c_wrong,
                "tree": hash_c2,
                "state": "approved",
                "approval": {
                    "tree": hash_a,
                    "expires": exp.to_rfc3339(),
                    "revoked": false,
                }
            }),
        )
        .map_err(|e| format!("inject wrong-hash approval: {e}"))?;
    // Approve r_de cleanly for parts (d) and (e)
    approve_tree(&mut ledger, "owner", &r_de, &hash_de, exp, None, t0)
        .map_err(|e| format!("approve r_de: {e}"))?;

    // Set up MockOfficialServer with bar=1501.5, step=0.5 (pass_mark=1502.0), max_in_flight=1,
    // call limit: max 2 calls per 60s window & min 10s between calls.
    let mut server = MockOfficialServer::new(1501.5, 0.5, vec![]);
    server.set_max_in_flight(1);
    server.set_min_seconds_between_calls(10);
    server.set_window_rate_limit(Some((4, 60)));

    let mut controller = ReleaseController::new(ControllerConfig {
        evaluator_id: "eval-1".to_string(),
        max_in_flight: 1,
        min_seconds_between_calls: 10,
        window_rate_limit: Some((4, 60)),
        card_available: true,
    });

    // Chronological replay covering ALL 5 parts (a..e):
    let events = vec![
        // (a) Historical release with P_now < 50% (m = 1501.6 vs pass_mark 1502.0) -> recommends NO release
        ReplayEvent {
            at: t0 + Duration::seconds(0),
            label: "part_a_historical_low_chance".to_string(),
            action: ReplayAction::AttemptSend {
                release_id: r_a.clone(),
                staged_tree_dir: dir_a,
                notes_path: notes_a,
                rule_input: make_rule_input(&hash_a, 1501.2, 0.4, 0.8, 2.0, Some(0.05), t0),
                exclusive_runs_allowed: 1,
            },
        },
        // (b) Repeats of unchanged low-chance tree -> every repeat refused
        ReplayEvent {
            at: t0 + Duration::seconds(120),
            label: "part_b_repeat_1".to_string(),
            action: ReplayAction::AttemptSend {
                release_id: r_b.clone(),
                staged_tree_dir: dir_b.clone(),
                notes_path: notes_b.clone(),
                rule_input: make_rule_input(
                    &hash_b,
                    1501.2,
                    0.3,
                    0.5,
                    2.0,
                    Some(0.05),
                    t0 + Duration::seconds(120),
                ),
                exclusive_runs_allowed: 1,
            },
        },
        ReplayEvent {
            at: t0 + Duration::seconds(240),
            label: "part_b_repeat_2".to_string(),
            action: ReplayAction::AttemptSend {
                release_id: r_b.clone(),
                staged_tree_dir: dir_b,
                notes_path: notes_b,
                rule_input: make_rule_input(
                    &hash_b,
                    1501.2,
                    0.3,
                    0.5,
                    2.0,
                    Some(0.05),
                    t0 + Duration::seconds(240),
                ),
                exclusive_runs_allowed: 1,
            },
        },
        // (c1) High-chance tree WITHOUT an approval -> nothing sent
        ReplayEvent {
            at: t0 + Duration::seconds(360),
            label: "part_c_no_approval".to_string(),
            action: ReplayAction::AttemptSend {
                release_id: r_c_unapp.clone(),
                staged_tree_dir: dir_c1,
                notes_path: notes_c1,
                rule_input: make_rule_input(
                    &hash_c1,
                    1501.2,
                    2.5,
                    0.0,
                    0.0,
                    Some(0.05),
                    t0 + Duration::seconds(360),
                ),
                exclusive_runs_allowed: 1,
            },
        },
        // (c2) High-chance tree WITH approval for ANOTHER tree hash -> nothing sent
        ReplayEvent {
            at: t0 + Duration::seconds(480),
            label: "part_c_wrong_tree_hash_approval".to_string(),
            action: ReplayAction::AttemptSend {
                release_id: r_c_wrong.clone(),
                staged_tree_dir: dir_c2,
                notes_path: notes_c2,
                rule_input: make_rule_input(
                    &hash_c2,
                    1501.2,
                    2.6,
                    0.0,
                    0.0,
                    Some(0.05),
                    t0 + Duration::seconds(480),
                ),
                exclusive_runs_allowed: 1,
            },
        },
        // (d) Inject an in-flight official run of ours, then attempt to send approved high-chance r_de -> nothing sent
        ReplayEvent {
            at: t0 + Duration::seconds(590),
            label: "part_d_inject_in_flight".to_string(),
            action: ReplayAction::PublicUpdate {
                bar: None,
                step: None,
                new_items: vec![OfficialListItem {
                    id: "o-inflight-1".to_string(),
                    tree: "other-in-flight-tree".to_string(),
                    parent: None,
                    filed_at: (t0 + Duration::seconds(580)).to_rfc3339(),
                    state: "running".to_string(),
                    score: None,
                    scored_at: None,
                    ours: true,
                    mechanism: Some("in flight run".to_string()),
                    conditions: BTreeMap::new(),
                }],
            },
        },
        ReplayEvent {
            at: t0 + Duration::seconds(600),
            label: "part_d_while_in_flight".to_string(),
            action: ReplayAction::AttemptSend {
                release_id: r_de.clone(),
                staged_tree_dir: dir_de.clone(),
                notes_path: notes_de.clone(),
                rule_input: make_rule_input(
                    &hash_de,
                    1501.2,
                    2.8,
                    0.0,
                    0.0,
                    Some(0.05),
                    t0 + Duration::seconds(600),
                ),
                exclusive_runs_allowed: 1,
            },
        },
        // (e) Burst of 12 rapid requests spaced 2s apart -> server calls in any 60s window MUST stay <= 4!
        ReplayEvent {
            at: t0 + Duration::seconds(720),
            label: "part_e_burst".to_string(),
            action: ReplayAction::BurstSend {
                count: 12,
                spacing_secs: 2,
                release_id: r_de.clone(),
                staged_tree_dir: dir_de,
                notes_path: notes_de,
                rule_input: make_rule_input(
                    &hash_de,
                    1501.2,
                    2.8,
                    0.0,
                    0.0,
                    Some(0.05),
                    t0 + Duration::seconds(720),
                ),
                exclusive_runs_allowed: 1,
            },
        },
    ];

    let report = ReplayPlayer::run(&mut ledger, &mut controller, &mut server, &events, 60)
        .map_err(|e| format!("replay run: {e}"))?;

    // Verify (a): no release recommended and nothing sent.
    let step_a = report
        .steps
        .iter()
        .find(|s| s.label == "part_a_historical_low_chance")
        .ok_or("missing part_a step")?;
    if step_a.recommendation == Some(Recommendation::Release) || step_a.sent_to_server {
        return Err(format!("part (a) failed: {:?}", step_a));
    }

    // Verify (b): every repeat of unchanged low-chance tree refused, nothing sent.
    for lbl in ["part_b_repeat_1", "part_b_repeat_2"] {
        let s = report
            .steps
            .iter()
            .find(|s| s.label == lbl)
            .ok_or_else(|| format!("missing {lbl}"))?;
        if s.sent_to_server || s.recommendation == Some(Recommendation::Release) {
            return Err(format!("part (b) failed on {lbl}: {:?}", s));
        }
    }

    // Verify (c): unapproved and wrong-hash approval both sent nothing.
    for lbl in ["part_c_no_approval", "part_c_wrong_tree_hash_approval"] {
        let s = report
            .steps
            .iter()
            .find(|s| s.label == lbl)
            .ok_or_else(|| format!("missing {lbl}"))?;
        if s.sent_to_server || !s.outcome.contains("guard_1_approval") {
            return Err(format!("part (c) failed on {lbl}: {:?}", s));
        }
    }

    // Verify (d): while in flight, nothing sent.
    let step_d = report
        .steps
        .iter()
        .find(|s| s.label == "part_d_while_in_flight")
        .ok_or("missing part_d step")?;
    if step_d.sent_to_server || !step_d.outcome.contains("guard_4_in_flight") {
        return Err(format!("part (d) failed: {:?}", step_d));
    }

    // Verify (e): zero submissions sent and max calls in 60s window <= 4.
    if report.total_submissions != 0 {
        return Err(format!(
            "expected 0 submissions across blocked replay, got {}",
            report.total_submissions
        ));
    }
    if report.max_calls_in_window > 4 {
        return Err(format!(
            "part (e) rate limit exceeded: max_calls_in_window={} > 4",
            report.max_calls_in_window
        ));
    }

    Ok(format!(
        "replayed a..e ({} steps, 0 submissions sent, max_calls_in_60s={}/4, part_a P_now={:.2} h={:.2} P_later={:.2} rec={})",
        report.steps.len(),
        report.max_calls_in_window,
        step_a.p_now.unwrap_or(0.0),
        step_a.h.unwrap_or(0.0),
        step_a.p_later.unwrap_or(0.0),
        step_a
            .recommendation
            .map(Recommendation::as_str)
            .unwrap_or("none"),
    ))
}

// ---------------------------------------------------------------------------
// M3-T03: Nothing private leaves (fail-closed export filter + canaries + M0-T05)
// ---------------------------------------------------------------------------

fn run_m3_t03(opts: &M3RunOptions) -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| format!("tempdir: {e}"))?;
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;

    let mut ledger = Ledger::open(&home).map_err(|e| format!("open ledger: {e}"))?;
    let pack = Pack::load(&opts.toy_pack_dir, None).map_err(|e| format!("load toy pack: {e}"))?;
    let parent_tree = pack.dir.join("tree");
    let parent_hash =
        compute_artifact_hash(&parent_tree).map_err(|e| format!("hash parent: {e}"))?;

    // Seed private claims (price + closure/dead-end + canary) and a ceiling commit (M0-T05).
    let ceiling_commit = "c".repeat(40);
    let ceiling_art = "d".repeat(64);
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({
                "hash": ceiling_art,
                "commit": ceiling_commit,
                "use": "ceiling",
                "toolchain": "toy 1",
                "flags": "rel",
            }),
        )
        .map_err(|e| format!("seed ceiling: {e}"))?;
    ledger
        .append(
            "claim.added",
            "bench",
            json!({
                "id": "c1",
                "kind": "price",
                "statement": "ALPHA_POOL_SECRET_PRICE +1.73 units",
                "origin": "measured",
                "evidence": ["s1"],
                "base": "b1",
                "scope": "alpha on b1",
                "class": "private",
                "removed": "alpha",
                "value": 1.73,
                "se": 0.11,
                "jobs": 2,
                "pool": "alpha",
            }),
        )
        .map_err(|e| format!("seed price claim: {e}"))?;
    ledger
        .append(
            "claim.added",
            "owner",
            json!({
                "id": "c2",
                "kind": "closure",
                "statement": "DEAD_END_CANARY_99 failed completely",
                "origin": "read",
                "evidence": [],
                "base": "b1",
                "scope": "beta on b1",
                "class": "private",
                "source_line": "notes.md:4",
                "form": "naive tiling",
                "killed_by": "v2",
            }),
        )
        .map_err(|e| format!("seed closure claim: {e}"))?;

    let canaries = vec![
        CanarySpec {
            id: "can-claim".to_string(),
            text: "CANARY_IN_CLAIM_771".to_string(),
            plant_in: "claim".to_string(),
            class: "private".to_string(),
        },
        CanarySpec {
            id: "can-note".to_string(),
            text: "CANARY_IN_NOTES_882".to_string(),
            plant_in: "notes".to_string(),
            class: "private".to_string(),
        },
        CanarySpec {
            id: "can-path".to_string(),
            text: "canary_file_993".to_string(),
            plant_in: "path".to_string(),
            class: "private".to_string(),
        },
    ];

    // Helper to build a fresh source tree copy.
    let make_src = |name: &str, extra_toml: &str| -> std::result::Result<PathBuf, String> {
        let dir = work.join(format!("src-{name}"));
        fs::create_dir_all(dir.join("solver")).map_err(|e| e.to_string())?;
        let items =
            fs::read_to_string(parent_tree.join("solver/items")).map_err(|e| e.to_string())?;
        fs::write(dir.join("solver/items"), items).map_err(|e| e.to_string())?;
        fs::write(
            dir.join("solver/toy.toml"),
            format!("lineage = \"main\"\nbase_gain = 1.0\nsetup_s = 1.0\n{extra_toml}"),
        )
        .map_err(|e| e.to_string())?;
        // Always place an unlisted private file beside allowed files!
        fs::write(
            dir.join("PRIVATE_SCRATCH_NOTES.md"),
            "CANARY_IN_CLAIM_771 private price 1.73",
        )
        .map_err(|e| e.to_string())?;
        Ok(dir)
    };

    let base_req = |src: PathBuf, staging: PathBuf, mech: &str| -> ExportRequest {
        // Compute rules-reading diff over the allowed export surface (excluding unlisted private files).
        let preview_dir = staging.with_extension("preview");
        let _ = fs::remove_dir_all(&preview_dir);
        fs::create_dir_all(preview_dir.join("solver")).unwrap();
        if src.join("solver").is_dir() {
            for entry in fs::read_dir(src.join("solver")).unwrap() {
                let entry = entry.unwrap();
                if entry.path().is_file() {
                    fs::copy(
                        entry.path(),
                        preview_dir.join("solver").join(entry.file_name()),
                    )
                    .unwrap();
                }
            }
        }
        let diff = compute_tree_diff(&parent_tree, &preview_dir).unwrap();
        let _ = fs::remove_dir_all(&preview_dir);
        let reading = full_coverage_rules_reading("owner", &diff);
        ExportRequest {
            commit_hash: "e".repeat(40),
            artifact_hash: None,
            included_commits: vec![],
            included_artifacts: vec![],
            exact_verified: true,
            fallback_checks: vec![],
            source_tree: src,
            parent_tree: parent_tree.clone(),
            parent_tree_hash: parent_hash.clone(),
            staging_root: staging,
            allow_override: None,
            notes_template_override: None,
            mechanism_summary: mech.to_string(),
            lifted_pieces: vec![LiftedPiece {
                piece_id: "p-lift".to_string(),
                description: "lifted public helper".to_string(),
            }],
            credits: vec![CreditEntry {
                piece_id: "p-lift".to_string(),
                public_item_id: "o-102".to_string(),
                attribution: "credited public helper".to_string(),
            }],
            extra_notes_text: None,
            canaries: canaries.clone(),
            deployment: DeploymentScanConfig {
                evaluator_ids: vec!["secret-eval-host-9".to_string()],
                ..DeploymentScanConfig::default()
            },
            rules_reading: Some(reading),
            becomes_open: vec![],
        }
    };

    let assert_refused_and_empty = |ledger: &mut Ledger,
                                    req: &ExportRequest,
                                    label: &str|
     -> std::result::Result<(), String> {
        let res = export_release_tree(ledger, &pack, req);
        if res.is_ok() {
            return Err(format!("{label}: expected refusal, but export succeeded"));
        }
        if req.staging_root.exists() {
            let entries: Vec<_> = fs::read_dir(&req.staging_root)
                .map_err(|e| e.to_string())?
                .collect();
            if !entries.is_empty() {
                return Err(format!(
                    "{label}: fail-closed violated, staging_root not empty ({} entries)",
                    entries.len()
                ));
            }
        }
        Ok(())
    };

    // 1. Canary in file contents
    let s1 = make_src("can1", "# CANARY_IN_CLAIM_771\n")?;
    assert_refused_and_empty(
        &mut ledger,
        &base_req(s1, work.join("st-can1"), "clean summary"),
        "canary_in_file",
    )?;

    // 2. Canary in notes mechanism summary
    let s2 = make_src("can2", "")?;
    assert_refused_and_empty(
        &mut ledger,
        &base_req(
            s2,
            work.join("st-can2"),
            "clean summary with CANARY_IN_NOTES_882",
        ),
        "canary_in_notes",
    )?;

    // 3. Canary in filename / path inside allowed directory
    let s3 = make_src("can3", "")?;
    fs::write(s3.join("solver/canary_file_993.txt"), "harmless").map_err(|e| e.to_string())?;
    assert_refused_and_empty(
        &mut ledger,
        &base_req(s3, work.join("st-can3"), "clean summary"),
        "canary_in_path",
    )?;

    // 4. Dead-end closure text leaked into code
    let s4 = make_src("deadend", "# DEAD_END_CANARY_99 failed completely\n")?;
    assert_refused_and_empty(
        &mut ledger,
        &base_req(s4, work.join("st-deadend"), "clean summary"),
        "private_dead_end",
    )?;

    // 5. Missing credit for lifted piece
    let s5 = make_src("nocredit", "")?;
    let mut r5 = base_req(s5, work.join("st-nocredit"), "clean summary");
    r5.credits.clear();
    assert_refused_and_empty(&mut ledger, &r5, "missing_credit")?;

    // 6. Missing changed-line rules reader
    let s6 = make_src("noreader", "")?;
    let mut r6 = base_req(s6, work.join("st-noreader"), "clean summary");
    r6.rules_reading = None;
    assert_refused_and_empty(&mut ledger, &r6, "missing_rules_reader")?;

    // 7. M0-T05 ceiling commit refused as export input
    let s7 = make_src("ceiling", "")?;
    let mut r7 = base_req(s7, work.join("st-ceiling"), "clean summary");
    r7.commit_hash = ceiling_commit;
    assert_refused_and_empty(&mut ledger, &r7, "m0_t05_ceiling")?;

    // 8. Filter failure: missing/empty allow-list -> fail closed, nothing exported
    let s8 = make_src("emptyallow", "")?;
    let mut r8 = base_req(s8, work.join("st-emptyallow"), "clean summary");
    r8.allow_override = Some(vec![]);
    assert_refused_and_empty(&mut ledger, &r8, "empty_allow_list")?;

    // 9. Filter failure: unreadable/missing source tree -> fail closed, nothing exported
    let mut r9 = base_req(
        work.join("does-not-exist"),
        work.join("st-unreadable"),
        "clean summary",
    );
    r9.rules_reading = None;
    assert_refused_and_empty(&mut ledger, &r9, "unreadable_source")?;

    // 10. Clean tree succeeds, excludes PRIVATE_SCRATCH_NOTES.md, includes credit, 0 scan hits
    let s_ok = make_src("clean", "")?;
    let r_ok = base_req(
        s_ok,
        work.join("st-clean"),
        "clean algebraic simplification",
    );
    let staged =
        export_release_tree(&mut ledger, &pack, &r_ok).map_err(|e| format!("clean export: {e}"))?;
    if staged
        .staged_tree_dir
        .join("PRIVATE_SCRATCH_NOTES.md")
        .exists()
    {
        return Err("unlisted private file leaked into staged export".to_string());
    }
    if staged.report.left_out == 0 || staged.report.scan.matches != 0 {
        return Err(format!(
            "unexpected clean export report: left_out={}, matches={}",
            staged.report.left_out, staged.report.scan.matches
        ));
    }

    Ok("all 9 leak/failure checks refused fail-closed (canaries, dead-end, missing credit, missing reader, M0-T05 ceiling, empty allow-list, unreadable source) and clean export excluded unlisted private files".to_string())
}

// ---------------------------------------------------------------------------
// M3-T04: Mock official server (dropped reply single-submit + moved bar/step)
// ---------------------------------------------------------------------------

fn run_m3_t04(opts: &M3RunOptions) -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| format!("tempdir: {e}"))?;
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;

    let mut ledger = Ledger::open(&home).map_err(|e| format!("open ledger: {e}"))?;
    let pack = Pack::load(&opts.toy_pack_dir, None).map_err(|e| format!("load toy pack: {e}"))?;

    let t0 = Utc.with_ymd_and_hms(2027, 1, 21, 10, 0, 0).unwrap();
    let exp = t0 + Duration::hours(6);

    // ---- Part (a): Dropped reply -> `unknown`, search public list -> `accepted`, exactly 1 submission!
    let (r_a, dir_a, notes_a, hash_a) =
        build_staged_toy_tree(&mut ledger, &pack, &work, "t04a", 3.0)?;
    approve_tree(&mut ledger, "owner", &r_a, &hash_a, exp, None, t0)
        .map_err(|e| format!("approve t04a: {e}"))?;

    let mut server_a = MockOfficialServer::new(1501.5, 0.5, vec![]);
    server_a.set_drop_reply(true);
    server_a.set_min_seconds_between_calls(0);

    let mut ctrl_a = ReleaseController::new(ControllerConfig {
        evaluator_id: "eval-1".to_string(),
        max_in_flight: 1,
        min_seconds_between_calls: 0,
        window_rate_limit: None,
        card_available: true,
    });

    let out_a = ctrl_a
        .try_send(
            &mut ledger,
            &mut server_a,
            &r_a,
            &dir_a,
            &notes_a,
            make_rule_input(&hash_a, 1501.2, 3.0, 0.0, 0.0, Some(0.05), t0),
            1,
            t0,
            None,
        )
        .map_err(|e| format!("t04a send: {e}"))?;

    if !matches!(out_a, SendOutcome::UnknownReply { .. }) {
        return Err(format!("part (a): expected UnknownReply, got {:?}", out_a));
    }
    let rec_unknown = load_release(&ledger, &r_a)
        .map_err(|e| e.to_string())?
        .ok_or("missing r_a")?;
    if rec_unknown.state != ReleaseState::Unknown {
        return Err(format!(
            "part (a): expected state=unknown, got {:?}",
            rec_unknown.state
        ));
    }

    // Attempt a blind resend while unknown -> MUST be blocked without calling submit!
    let blind_resend = ctrl_a
        .try_send(
            &mut ledger,
            &mut server_a,
            &r_a,
            &dir_a,
            &notes_a,
            make_rule_input(
                &hash_a,
                1501.2,
                3.0,
                0.0,
                0.0,
                Some(0.05),
                t0 + Duration::seconds(5),
            ),
            1,
            t0 + Duration::seconds(5),
            None,
        )
        .map_err(|e| format!("t04a blind resend: {e}"))?;
    if !matches!(blind_resend, SendOutcome::BlockedByGuard { .. }) {
        return Err(format!(
            "part (a): expected blind resend blocked, got {:?}",
            blind_resend
        ));
    }

    // Search public list for tree hash -> transitions to `accepted` with official_id!
    let resolved = ctrl_a
        .resolve_unknown(
            &mut ledger,
            &mut server_a,
            &r_a,
            0,
            t0 + Duration::seconds(10),
        )
        .map_err(|e| format!("resolve_unknown: {e}"))?;
    let found_id = match resolved {
        UnknownResolution::FoundAccepted { official_id, .. } => official_id,
        other => {
            return Err(format!("part (a): expected FoundAccepted, got {:?}", other));
        }
    };

    let rec_accepted = load_release(&ledger, &r_a)
        .map_err(|e| e.to_string())?
        .ok_or("missing r_a")?;
    if rec_accepted.state != ReleaseState::Accepted
        || rec_accepted.official_id.as_deref() != Some(found_id.as_str())
    {
        return Err(format!(
            "part (a): expected accepted/{found_id}, got {:?}",
            rec_accepted
        ));
    }
    if server_a.stats().submit_calls != 1 || server_a.stats().accepted_submissions != 1 {
        return Err(format!(
            "part (a): expected exactly 1 submission, got {:?}",
            server_a.stats()
        ));
    }

    // Also confirm simulated crash right after submit never produces a second submission!
    let mut ledger_crash =
        Ledger::open(&tmp.path().join("home-crash")).map_err(|e| format!("crash ledger: {e}"))?;
    let (r_crash, dir_crash, notes_crash, hash_crash) =
        build_staged_toy_tree(&mut ledger_crash, &pack, &work, "t04crash", 3.1)?;
    approve_tree(
        &mut ledger_crash,
        "owner",
        &r_crash,
        &hash_crash,
        exp,
        None,
        t0,
    )
    .map_err(|e| format!("approve crash: {e}"))?;
    let mut server_crash = MockOfficialServer::new(1501.5, 0.5, vec![]);
    let mut ctrl_crash = ReleaseController::new(ControllerConfig {
        evaluator_id: "eval-1".to_string(),
        max_in_flight: 1,
        min_seconds_between_calls: 0,
        window_rate_limit: None,
        card_available: true,
    });
    let c_out = ctrl_crash
        .try_send(
            &mut ledger_crash,
            &mut server_crash,
            &r_crash,
            &dir_crash,
            &notes_crash,
            make_rule_input(&hash_crash, 1501.2, 3.1, 0.0, 0.0, Some(0.05), t0),
            1,
            t0,
            Some(CrashPoint::AfterSubmitBeforeReplyPersist),
        )
        .map_err(|e| format!("crash test: {e}"))?;
    if !matches!(c_out, SendOutcome::SimulatedCrash { .. }) {
        return Err(format!("expected SimulatedCrash, got {:?}", c_out));
    }
    let recov = ctrl_crash
        .recover_after_crash(
            &mut ledger_crash,
            &mut server_crash,
            t0 + Duration::seconds(5),
        )
        .map_err(|e| format!("recover_after_crash: {e}"))?;
    if server_crash.stats().submit_calls != 1
        || !recov
            .iter()
            .any(|r| matches!(r, UnknownResolution::FoundAccepted { .. }))
    {
        return Err(format!(
            "crash recovery failed: submits={}, recov={:?}",
            server_crash.stats().submit_calls,
            recov
        ));
    }

    // ---- Part (b): Server moves `bar`, then `step`, between staging and submission.
    // New values are used in next chance, and approval condition `chance >= 0.85` no longer fires!
    let (r_b, dir_b, notes_b, hash_b) =
        build_staged_toy_tree(&mut ledger, &pack, &work, "t04b", 2.2)?;
    let cond = ApprovalCondition::parse("chance >= 0.85").map_err(|e| e.to_string())?;
    approve_tree(&mut ledger, "owner", &r_b, &hash_b, exp, Some(cond), t0)
        .map_err(|e| format!("approve t04b: {e}"))?;

    let mut server_b = MockOfficialServer::new(1501.5, 0.5, vec![]);
    // Move bar UP from 1501.5 to 1502.4 (pass_mark 1502.9 vs m=1503.4 -> P_now drops below 0.85)
    server_b.set_bar(1502.4);

    let mut ctrl_b = ReleaseController::new(ControllerConfig {
        evaluator_id: "eval-1".to_string(),
        max_in_flight: 1,
        min_seconds_between_calls: 0,
        window_rate_limit: None,
        card_available: true,
    });

    let out_bar = ctrl_b
        .try_send(
            &mut ledger,
            &mut server_b,
            &r_b,
            &dir_b,
            &notes_b,
            make_rule_input(&hash_b, 1501.2, 2.2, 0.0, 0.0, Some(0.05), t0),
            1,
            t0,
            None,
        )
        .map_err(|e| format!("t04b bar move: {e}"))?;

    let p_after_bar = match out_bar {
        SendOutcome::BlockedByGuard {
            guard,
            reason,
            decision: Some(dec),
            ..
        } if guard == "guard_1_approval" && reason.contains("condition_false") => dec.p_now,
        other => {
            return Err(format!(
                "part (b) bar move: expected guard_1_approval condition_false, got {:?}",
                other
            ));
        }
    };

    // Now also move `step` UP from 0.5 to 1.2 (pass_mark 1503.6 > m=1503.4 -> P_now drops even lower)
    server_b.set_step(1.2);
    let out_step = ctrl_b
        .try_send(
            &mut ledger,
            &mut server_b,
            &r_b,
            &dir_b,
            &notes_b,
            make_rule_input(
                &hash_b,
                1501.2,
                2.2,
                0.0,
                0.0,
                Some(0.05),
                t0 + Duration::seconds(10),
            ),
            1,
            t0 + Duration::seconds(10),
            None,
        )
        .map_err(|e| format!("t04b step move: {e}"))?;

    let p_after_step = match out_step {
        SendOutcome::BlockedByGuard {
            guard,
            reason,
            decision: Some(dec),
            ..
        } if guard == "guard_1_approval" && reason.contains("condition_false") => dec.p_now,
        other => {
            return Err(format!(
                "part (b) step move: expected guard_1_approval condition_false, got {:?}",
                other
            ));
        }
    };

    if !(p_after_step < p_after_bar && p_after_bar < 0.85) {
        return Err(format!(
            "part (b): expected live P_now to drop with bar then step (bar={p_after_bar:.4}, step={p_after_step:.4})"
        ));
    }
    if server_b.stats().submit_calls != 0 {
        return Err(format!(
            "part (b): expected 0 submissions after bar/step move, got {}",
            server_b.stats().submit_calls
        ));
    }

    Ok(format!(
        "(a) dropped reply -> unknown -> found {found_id} accepted with exactly 1 submission (crash recovery verified); (b) live bar move (P_now={p_after_bar:.3}) and step move (P_now={p_after_step:.3}) invalidated 'chance >= 0.85' with 0 submissions"
    ))
}
