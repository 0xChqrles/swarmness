//! Wave 1 regression tests covering all `hx-release` findings from board post #161
//! (items #2, #3, #4, #5, #6, #10, #12, #13, #15).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use tempfile::TempDir;

use hx_core::{compute_artifact_hash, record_charter, ActionMode, Ledger, Pack};
use hx_judge::{CalibrationRecord, CalibrationTreeSummary, LiveBar, RelationState};
use hx_release::actuator::{
    approve_action, approve_block, compute_block_hash, has_action_terms_attestation,
    record_action_prediction, record_action_terms_attestation, record_observation,
    scan_payload_export_filter, stage_action, ActPrepareResult, ActSendReply, ActTypeSpec,
    ActionPrediction, ActionSendOutcome, ActionState, Actuator, ActuatorBackend, ObserveFindReply,
    ObserveReading, PayloadExportConfig, PayloadTripwireCheck, SendActionContext,
    StageActionRequest, APPROVAL_CANARY_PREFIX,
};
use hx_release::approval::approve_tree;
use hx_release::blocks::{
    build_goal_show_report, collect_relation_points_for_goal, collect_relation_points_from_ledger,
    update_relation, update_relation_for_goal, RelationConfig, HORIZON_24H_S,
};
use hx_release::controller::{
    finalize_post_release, handle_bar_moved, load_release, stage_release, ConfirmedStackEntry,
    ControllerConfig, CrashPoint, OpenPool, ReleaseController, ReleaseState, SendOutcome,
    StagePreconditions, UnknownResolution,
};
use hx_release::error::ReleaseError;
use hx_release::export::{
    compute_tree_diff, export_release_tree, full_coverage_rules_reading, DeploymentScanConfig,
    ExportRequest,
};
use hx_release::mock_server::{
    MockOfficialServer, OfficialBackend, OfficialListItem, OfficialWaitResponse,
    ToyPackOfficialServer,
};
use hx_release::panel::{load_prediction_table, record_prediction, record_prediction_result};
use hx_release::rule::{
    estimate_official_spread_and_bad_draw, evaluate_release_rule, OfficialRunObservation,
    PieceContribution, ReleaseRuleInput,
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn toy_pack_dir() -> PathBuf {
    repo_root().join("packs").join("toy")
}

fn ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .expect("valid RFC3339")
        .with_timezone(&Utc)
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "__pycache__" {
            continue;
        }
        let s = entry.path();
        let d = dst.join(&name);
        let meta = fs::symlink_metadata(&s).unwrap();
        if meta.file_type().is_dir() {
            copy_dir(&s, &d);
        } else if meta.file_type().is_file() {
            fs::copy(&s, &d).unwrap();
        }
    }
}

fn sample_calibration() -> CalibrationRecord {
    CalibrationRecord {
        lineage: "main".to_string(),
        evaluator_id: "eval-1".to_string(),
        local_mean: 1502.5,
        official_mean: 1501.0,
        offset: 1.5,
        error: 0.25,
        offset_sd: 0.25,
        measurement_floor: 0.25,
        trees: vec![
            CalibrationTreeSummary {
                tree_id: "t1".to_string(),
                series_id: Some("s1".to_string()),
                local_mean: 1502.5,
                official_mean: 1501.0,
                offset: 1.5,
                official_runs: 4,
                local_jobs: 4,
                measurement_var: 0.05,
            },
            CalibrationTreeSummary {
                tree_id: "t2".to_string(),
                series_id: Some("s2".to_string()),
                local_mean: 1503.5,
                official_mean: 1502.0,
                offset: 1.5,
                official_runs: 4,
                local_jobs: 4,
                measurement_var: 0.05,
            },
        ],
    }
}

fn make_rule_input(tree_id: &str, measured_diff: f64, now: DateTime<Utc>) -> ReleaseRuleInput {
    ReleaseRuleInput {
        tree_id: tree_id.to_string(),
        lineage: "main".to_string(),
        marked_ceiling: false,
        has_official_evaluator: true,
        live_bar: Some(LiveBar {
            bar: 1501.5,
            step: 0.5,
        }),
        bar_record_id: "bar:1".to_string(),
        calibration: Some(sample_calibration()),
        calibration_id: "x1".to_string(),
        parent_item_id: "o-101".to_string(),
        parent_official_mean: 1500.8,
        measured_diff,
        diff_verdict_id: "v1".to_string(),
        s_local: 0.15,
        pieces: vec![PieceContribution {
            piece_id: "p1".to_string(),
            verdict_id: Some("v1".to_string()),
            is_rider: false,
            measured_gain: measured_diff,
        }],
        s_official: 0.55,
        bad_draw_rate: 0.1,
        past_exclusivity: vec![],
        exclusive_runs_override: Some(2),
        queued_work: vec![],
        base_change_decays: vec![],
        service_jobs_per_hour: 2.0,
        hours_override: Some(0.0),
        public_runs: vec![],
        target_conditions: BTreeMap::new(),
        now,
        hazard_window_hours: 2.0,
        hazard_override: Some(0.02),
    }
}

fn make_export_fixture(tmp: &TempDir, ledger: &mut Ledger) -> (ExportRequest, PathBuf, PathBuf) {
    let parent_tree = tmp.path().join("parent_tree");
    let source_tree = tmp.path().join("source_tree");
    let staging_root = tmp.path().join("staging");
    copy_dir(&toy_pack_dir().join("tree"), &parent_tree);
    copy_dir(&toy_pack_dir().join("tree"), &source_tree);

    let updated_toml = "\
lineage = \"main\"
base_gain = 1.75
setup_s = 1.0
wrong_output = -1
wrong_all = false
fail_build = false
build_seconds = 0.0
run_seconds = 0.0
crash_at_trial = -1
";
    fs::write(source_tree.join("solver/toy.toml"), updated_toml).unwrap();

    let parent_hash = compute_artifact_hash(&parent_tree).unwrap();
    let expected_view = tmp.path().join("expected_view");
    copy_dir(&source_tree.join("solver"), &expected_view.join("solver"));
    let diff = compute_tree_diff(&parent_tree, &expected_view).unwrap();
    let reading = full_coverage_rules_reading("owner", &diff);
    let art_hash = compute_artifact_hash(&expected_view).unwrap();

    let commit = "commit-wave1-001";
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
        fallback_checks: vec![],
        source_tree: source_tree.clone(),
        parent_tree,
        parent_tree_hash: parent_hash,
        staging_root: staging_root.clone(),
        allow_override: None,
        notes_template_override: None,
        mechanism_summary: "Clean buffer reuse optimization.".to_string(),
        lifted_pieces: vec![],
        credits: vec![],
        extra_notes_text: None,
        canaries: vec![],
        deployment: DeploymentScanConfig {
            evaluator_ids: vec!["eval-secret-gpu-99".to_string()],
            host_names: vec!["top-secret-host.internal".to_string()],
            zone_paths: vec!["/srv/private-zone-h".to_string()],
            extra_forbidden: vec!["ultra-secret-token-xyz".to_string()],
        },
        rules_reading: Some(reading),
        becomes_open: vec![],
    };
    (req, source_tree, staging_root)
}

fn open_test_goal(
    ledger: &mut Ledger,
    goal_id: &str,
    mode: &str,
    max_per_day: u64,
    max_total: u64,
) {
    let charter = format!(
        r#"[goal]
statement = "Grow audience cleanly for {goal_id}"
horizon = "2027-04-01T00:00:00Z"
class = "private"

[done]
text = "Reach 5000 net_subscribers_90d"

[budget]
quota_share = {{ claude = 0.5, codex = 0.5 }}
grading_share = 0.0
owner_minutes_per_week = 30
money = 0

[[action]]
type = "post"
mode = "{mode}"
max_per_day = {max_per_day}
max_total = {max_total}

[forbidden]
types = ["dm"]
extra = []

[[limit]]
text = "No false promises."
"#
    );
    record_charter(ledger, goal_id, &charter, "owner").unwrap();
    ledger
        .append(
            "charter.changed",
            "owner",
            json!({
                "id": goal_id,
                "state": "active",
                "done_rule": {
                    "metric": "net_subscribers_90d",
                    "op": ">=",
                    "value": 5000.0,
                    "origin": "observed",
                    "rung": "outcome",
                },
            }),
        )
        .unwrap();
}

struct StubActuatorBackend {
    observe_result: std::result::Result<Vec<ObserveReading>, String>,
    send_calls: AtomicUsize,
}

impl StubActuatorBackend {
    fn failing_observe() -> Self {
        Self {
            observe_result: Err("observe endpoint down (503)".to_string()),
            send_calls: AtomicUsize::new(0),
        }
    }

    fn with_readings(readings: Vec<ObserveReading>) -> Self {
        Self {
            observe_result: Ok(readings),
            send_calls: AtomicUsize::new(0),
        }
    }
}

impl ActuatorBackend for StubActuatorBackend {
    fn act_types(&self) -> hx_release::Result<Vec<ActTypeSpec>> {
        Ok(vec![ActTypeSpec {
            action_type: "post".to_string(),
            does: "publish".to_string(),
            modes: vec!["manual".to_string(), "interface".to_string()],
        }])
    }

    fn act_prepare(
        &self,
        _artifact_dir: &Path,
        action_type: &str,
        _slot: u64,
        out_dir: &Path,
    ) -> hx_release::Result<ActPrepareResult> {
        fs::create_dir_all(out_dir)?;
        fs::write(out_dir.join("post.txt"), "hello world")?;
        let hash = compute_artifact_hash(out_dir)?;
        Ok(ActPrepareResult {
            action_type: action_type.to_string(),
            files: vec!["post.txt".to_string()],
            payload_hash: hash,
            payload_dir: out_dir.to_path_buf(),
        })
    }

    fn act_send(&self, _payload_dir: &Path) -> hx_release::Result<ActSendReply> {
        self.send_calls.fetch_add(1, Ordering::SeqCst);
        Ok(ActSendReply::Accepted {
            outside_id: "out-stub-1".to_string(),
        })
    }

    fn observe_read(
        &self,
        _metric: Option<&str>,
        _action_outside_id: Option<&str>,
    ) -> hx_release::Result<Vec<ObserveReading>> {
        match &self.observe_result {
            Ok(v) => Ok(v.clone()),
            Err(msg) => Err(ReleaseError::MockServer(msg.clone())),
        }
    }

    fn observe_find(&self, _payload_hash: &str) -> hx_release::Result<ObserveFindReply> {
        Ok(ObserveFindReply {
            found: false,
            id: None,
        })
    }
}

// ===========================================================================
// Finding #2: `has_action_terms_attestation` pack-level revocation & allow-list
// ===========================================================================

#[test]
fn finding_02_action_terms_pack_revocation_and_explicit_allowlist() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();

    // Unlisted negative/ambiguous strings must NEVER grant attestation!
    for bad in ["forbidden", "disallowed", "pending", "maybe", "", "unknown"] {
        record_action_terms_attestation(&mut ledger, "owner", "post", bad, None).unwrap();
        assert!(
            !has_action_terms_attestation(&ledger, "post", "toy-world").unwrap(),
            "value '{bad}' must NOT grant action_terms attestation"
        );
    }

    // Explicit positive allow-list grants attestation.
    for good in ["yes", "true", "permitted", "attested", "all", "post"] {
        record_action_terms_attestation(&mut ledger, "owner", "toy-world", good, None).unwrap();
        assert!(
            has_action_terms_attestation(&ledger, "post", "toy-world").unwrap(),
            "value '{good}' should grant action_terms attestation"
        );
    }

    // Pack-level revocation (`revoked`, `no`, `off`) MUST override prior pack-level grant!
    for revoke in ["revoked", "no", "off"] {
        record_action_terms_attestation(&mut ledger, "owner", "toy-world", "all", None).unwrap();
        assert!(has_action_terms_attestation(&ledger, "post", "toy-world").unwrap());

        record_action_terms_attestation(&mut ledger, "owner", "toy-world", revoke, None).unwrap();
        assert!(
            !has_action_terms_attestation(&ledger, "post", "toy-world").unwrap(),
            "pack-level '{revoke}' must revoke prior pack-level grant"
        );
    }

    // Pack-level revocation MUST also override a prior action-specific grant!
    record_action_terms_attestation(&mut ledger, "owner", "post", "yes", None).unwrap();
    assert!(has_action_terms_attestation(&ledger, "post", "toy-world").unwrap());
    record_action_terms_attestation(&mut ledger, "owner", "toy-world", "revoked", None).unwrap();
    assert!(
        !has_action_terms_attestation(&ledger, "post", "toy-world").unwrap(),
        "pack-level revocation must override prior action-level grant"
    );
}

// ===========================================================================
// Finding #3: Call-timestamp hydration across restart, real pacing,
//             ToyPackOfficialServer read counts, and persisted `unknown_since`
// ===========================================================================

#[test]
fn finding_03_rate_limit_hydration_pacing_and_persisted_unknown_turnover() {
    let tmp = TempDir::new().unwrap();
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();
    let t0 = ts("2027-02-01T10:00:00Z");

    // 1. Rate-limit hydration across restart (`bar.read` + `release.changed`)
    {
        let mut ledger = Ledger::open(&tmp.path().join("hydrate")).unwrap();
        let (req, _, _) = make_export_fixture(&tmp, &mut ledger);
        let staged = export_release_tree(&mut ledger, &pack, &req).unwrap();
        let rec = stage_release(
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
                predicted_mean: None,
                prediction_error: None,
                calibration_id: None,
                initial_chance: None,
            },
        )
        .unwrap();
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

        let mut ctrl1 = ReleaseController::new(ControllerConfig {
            min_seconds_between_calls: 60,
            ..ControllerConfig::default()
        });
        // First call at t0 performs `read(t0)` and returns pacing wait (never fabricating t0+60s).
        let out1 = ctrl1
            .try_send(
                &mut ledger,
                &mut server,
                &rec.id,
                &staged.staged_tree_dir,
                &staged.notes_path,
                make_rule_input(&staged.tree_hash, 2.5, t0),
                2,
                t0,
                None,
            )
            .unwrap();
        assert!(matches!(
            out1,
            SendOutcome::BlockedByGuard { ref guard, .. } if guard == "guard_5_call_rate"
        ));
        assert_eq!(server.stats().call_timestamps, vec![t0]);
        drop(ctrl1);
        drop(ledger);

        // Simulate process restart at t0 + 15s: fresh controller MUST hydrate `bar.read` timestamp
        // from ledger and block BEFORE calling backend!
        let mut ledger2 = Ledger::open(&tmp.path().join("hydrate")).unwrap();
        let mut ctrl2 = ReleaseController::from_ledger(
            ControllerConfig {
                min_seconds_between_calls: 60,
                ..ControllerConfig::default()
            },
            &ledger2,
        )
        .unwrap();
        let out_after_restart = ctrl2
            .try_send(
                &mut ledger2,
                &mut server,
                &rec.id,
                &staged.staged_tree_dir,
                &staged.notes_path,
                make_rule_input(&staged.tree_hash, 2.5, t0 + Duration::seconds(15)),
                2,
                t0 + Duration::seconds(15),
                None,
            )
            .unwrap();
        assert!(matches!(
            out_after_restart,
            SendOutcome::BlockedByGuard { ref guard, .. } if guard == "guard_5_call_rate"
        ));
        assert_eq!(
            server.stats().total_calls,
            1,
            "restarted controller must not bypass min_seconds_between_calls"
        );
    }

    // 2. ToyPackOfficialServer::submit does NOT fire uncounted extra `./official read` calls
    {
        let mut ledger = Ledger::open(&tmp.path().join("toy_srv_ledger")).unwrap();
        let (req, _, _) = make_export_fixture(&tmp, &mut ledger);
        let staged = export_release_tree(&mut ledger, &pack, &req).unwrap();

        let mut toy_srv =
            ToyPackOfficialServer::from_toy_pack(&toy_pack_dir(), &tmp.path().join("toy_srv"))
                .unwrap();
        let _ = toy_srv.read(t0).unwrap();
        let _ = toy_srv
            .submit(
                &staged.staged_tree_dir,
                &staged.notes_path,
                t0 + Duration::seconds(10),
            )
            .unwrap();
        let (toy_r, toy_s, _) = toy_srv.toy_state_call_counts().unwrap();
        assert_eq!(toy_r, toy_srv.stats().read_calls);
        assert_eq!(toy_r, 1);
        assert_eq!(toy_s, 1);
    }

    // 3. Persisted `unknown_since` prevents premature `unknown -> approved` after crash
    {
        let ledger_dir = tmp.path().join("unknown_turnover");
        let mut ledger = Ledger::open(&ledger_dir).unwrap();
        let (req, _, _) = make_export_fixture(&tmp, &mut ledger);
        let staged = export_release_tree(&mut ledger, &pack, &req).unwrap();
        let rec = stage_release(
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
                predicted_mean: None,
                prediction_error: None,
                calibration_id: None,
                initial_chance: None,
            },
        )
        .unwrap();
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
        // Crash right after `sent` before server shows the lagging submission.
        let crash = ctrl
            .try_send(
                &mut ledger,
                &mut server,
                &rec.id,
                &staged.staged_tree_dir,
                &staged.notes_path,
                make_rule_input(&staged.tree_hash, 2.5, t0),
                2,
                t0,
                Some(CrashPoint::AfterSentBeforeSubmit),
            )
            .unwrap();
        assert!(matches!(crash, SendOutcome::SimulatedCrash { .. }));
        drop(ledger);

        // Recovery #1 at t0+10s with empty queue: MUST stay `StillSearching`, NEVER flip to `approved`!
        let mut ledger_r1 = Ledger::open(&ledger_dir).unwrap();
        let mut ctrl_r1 = ReleaseController::new(ControllerConfig {
            min_seconds_between_calls: 0,
            ..ControllerConfig::default()
        });
        let res1 = ctrl_r1
            .recover_after_crash(&mut ledger_r1, &mut server, t0 + Duration::seconds(10))
            .unwrap();
        assert!(matches!(
            res1[0],
            UnknownResolution::StillSearching {
                polls_completed: 1,
                ..
            }
        ));
        assert_eq!(
            load_release(&ledger_r1, &rec.id).unwrap().unwrap().state,
            ReleaseState::Unknown
        );
        drop(ledger_r1);

        // Recovery #2 at t0+40s (only 30s elapsed < 60s turnover): STILL searching even on poll 2!
        let mut ledger_r2 = Ledger::open(&ledger_dir).unwrap();
        let mut ctrl_r2 = ReleaseController::new(ControllerConfig {
            min_seconds_between_calls: 0,
            ..ControllerConfig::default()
        });
        let res2 = ctrl_r2
            .recover_after_crash(&mut ledger_r2, &mut server, t0 + Duration::seconds(40))
            .unwrap();
        assert!(matches!(
            res2[0],
            UnknownResolution::StillSearching {
                polls_completed: 2,
                ..
            }
        ));

        // Now a lagging submission appears on the public list at t0+50s -> FoundAccepted, 0 duplicate submits!
        server.inject_item(OfficialListItem {
            id: "o-lagging-1".to_string(),
            tree: staged.tree_hash.clone(),
            parent: None,
            filed_at: t0.to_rfc3339(),
            state: "queued".to_string(),
            score: None,
            scored_at: None,
            ours: true,
            mechanism: None,
            conditions: BTreeMap::new(),
        });
        let res3 = ctrl_r2
            .resolve_unknown(
                &mut ledger_r2,
                &mut server,
                &rec.id,
                0,
                t0 + Duration::seconds(50),
            )
            .unwrap();
        assert_eq!(
            res3,
            UnknownResolution::FoundAccepted {
                release_id: rec.id.clone(),
                official_id: "o-lagging-1".to_string(),
            }
        );
        assert_eq!(server.stats().submit_calls, 0);
    }
}

// ===========================================================================
// Finding #4: Guard 3 fails closed on `observe_read` error & `at_source: None`,
//             and terminal `ActionState::Refused` cannot be resent
// ===========================================================================

#[test]
fn finding_04_actuator_guard3_fail_closed_and_refused_terminal() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    open_test_goal(&mut ledger, "g4", "interface", 1, 5);
    record_action_terms_attestation(&mut ledger, "owner", "toy-world", "all", None).unwrap();

    let now = ts("2027-02-01T12:00:00Z");
    let actuator = Actuator::new();

    // 1. Guard 3 fails CLOSED when `observe_read` returns `Err(...)`.
    let backend_err = StubActuatorBackend::failing_observe();
    let p1 = backend_err
        .act_prepare(tmp.path(), "post", 1, &tmp.path().join("pay1"))
        .unwrap();
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-obs-err".to_string(),
            goal: "g4".to_string(),
            action_type: "post".to_string(),
            mode: Some(ActionMode::Interface),
            payload_hash: p1.payload_hash.clone(),
            job: None,
            slot: Some(1),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    )
    .unwrap();
    record_action_prediction(
        &mut ledger,
        "bench",
        &ActionPrediction {
            action_id: "a-obs-err".to_string(),
            payload_hash: p1.payload_hash.clone(),
            goal: "g4".to_string(),
            metric: "follows_24h".to_string(),
            local_metric: None,
            local_value: None,
            predicted_mean: 20.0,
            predicted_error: 4.0,
            predicted_at: now,
            relation_fitted: false,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-obs-err",
        &p1.payload_hash,
        now + Duration::hours(6),
        now,
    )
    .unwrap();

    let res_err = actuator
        .try_send(
            &mut ledger,
            "release",
            &backend_err,
            &SendActionContext {
                action_id: "a-obs-err".to_string(),
                payload_dir: p1.payload_dir.clone(),
                pack_name: "toy-world".to_string(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res_err,
        ActionSendOutcome::GuardFailed {
            guard_number: 3,
            ref guard,
            ..
        } if guard == "guard_3_observe_unavailable"
    ));
    assert_eq!(backend_err.send_calls.load(Ordering::SeqCst), 0);

    // 2. Guard 3 conservatively counts `extra_today` when `at_source` is `None`.
    let backend_none_ts = StubActuatorBackend::with_readings(vec![ObserveReading {
        metric: "follows_24h".to_string(),
        value: 15.0,
        at_source: None,
        horizon_s: None,
        action: Some("external-untracked-post-1".to_string()),
    }]);
    let res_daily = actuator
        .try_send(
            &mut ledger,
            "release",
            &backend_none_ts,
            &SendActionContext {
                action_id: "a-obs-err".to_string(),
                payload_dir: p1.payload_dir.clone(),
                pack_name: "toy-world".to_string(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res_daily,
        ActionSendOutcome::GuardFailed {
            guard_number: 3,
            ref guard,
            ..
        } if guard == "guard_3_rate_limit_daily"
    ));
    assert_eq!(backend_none_ts.send_calls.load(Ordering::SeqCst), 0);

    // 3. Terminal `ActionState::Refused` (e.g. from Guard 5 tripwire failure) can NEVER be resent!
    let backend_ok = StubActuatorBackend::with_readings(vec![]);
    let p2_dir = tmp.path().join("pay2");
    fs::create_dir_all(&p2_dir).unwrap();
    fs::write(p2_dir.join("post.txt"), "second distinct post").unwrap();
    let p2_hash = compute_artifact_hash(&p2_dir).unwrap();
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-refused".to_string(),
            goal: "g4".to_string(),
            action_type: "post".to_string(),
            mode: Some(ActionMode::Interface),
            payload_hash: p2_hash.clone(),
            job: None,
            slot: Some(2),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    )
    .unwrap();
    record_action_prediction(
        &mut ledger,
        "bench",
        &ActionPrediction {
            action_id: "a-refused".to_string(),
            payload_hash: p2_hash.clone(),
            goal: "g4".to_string(),
            metric: "follows_24h".to_string(),
            local_metric: None,
            local_value: None,
            predicted_mean: 20.0,
            predicted_error: 4.0,
            predicted_at: now,
            relation_fitted: false,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-refused",
        &p2_hash,
        now + Duration::hours(6),
        now,
    )
    .unwrap();

    // First attempt fails Guard 5 -> transitions action to terminal `Refused`.
    let first = actuator
        .try_send(
            &mut ledger,
            "release",
            &backend_ok,
            &SendActionContext {
                action_id: "a-refused".to_string(),
                payload_dir: p2_dir.clone(),
                pack_name: "toy-world".to_string(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![PayloadTripwireCheck {
                    id: "tw-1".to_string(),
                    passed: false,
                    detail: Some("tripwire tripped".to_string()),
                }],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        first,
        ActionSendOutcome::GuardFailed {
            guard_number: 5,
            ..
        }
    ));
    assert_eq!(
        hx_release::actuator::load_action(&ledger, "a-refused")
            .unwrap()
            .unwrap()
            .state,
        ActionState::Refused
    );

    // Second attempt with clean tripwires MUST still be rejected immediately (0 send calls)!
    let second = actuator
        .try_send(
            &mut ledger,
            "release",
            &backend_ok,
            &SendActionContext {
                action_id: "a-refused".to_string(),
                payload_dir: p2_dir,
                pack_name: "toy-world".to_string(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        second,
        ActionSendOutcome::GuardFailed { ref guard, .. } if guard == "guard_4_terminal_refused"
    ));
    assert_eq!(backend_ok.send_calls.load(Ordering::SeqCst), 0);
}

// ===========================================================================
// Findings #5 & #13: Export filter hardening, alert sanitization, UTF-8 safety
// ===========================================================================

#[test]
fn finding_05_and_13_export_filter_hardening_and_utf8_safety() {
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();

    // 1. Alert sanitization: raw secret deployment pattern MUST NOT appear in `alert.sent`!
    {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (mut req, _, _) = make_export_fixture(&tmp, &mut ledger);
        req.mechanism_summary = "Built on top-secret-host.internal".to_string();
        let err = export_release_tree(&mut ledger, &pack, &req).unwrap_err();
        assert!(matches!(
            err,
            ReleaseError::ExportRefused { ref step, .. } if step == "scan"
        ));
        let alert = ledger
            .all_events()
            .unwrap()
            .into_iter()
            .rfind(|e| e.event_type == "alert.sent")
            .expect("alert.sent recorded");
        let alert_json = serde_json::to_string(&alert.data).unwrap();
        assert!(
            !alert_json.contains("top-secret-host.internal"),
            "alert.sent leaked raw secret indicator: {alert_json}"
        );
    }

    // 2. Nested forbidden dirs (`.git`, `streams`, `ledger`, `audit`, `anchors`) refused in BOTH
    //    `export_release_tree` (including `solver/**/*.rs` and `*/foo.rs`) and `scan_payload_export_filter`!
    for nested in [
        "solver/.git/config",
        "solver/streams/leg.jsonl",
        "solver/ledger/events.jsonl",
        "solver/audit/cases.json",
        "solver/anchors/set.json",
    ] {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (req, source_tree, _) = make_export_fixture(&tmp, &mut ledger);
        let p = source_tree.join(nested);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, "forbidden content").unwrap();
        let err = export_release_tree(&mut ledger, &pack, &req).unwrap_err();
        assert!(
            matches!(
                err,
                ReleaseError::ExportRefused { ref reason, .. } if reason == "never_exported_path"
            ),
            "nested forbidden path '{nested}' must be refused, got {err:?}"
        );

        // Also test `scan_payload_export_filter` on nested forbidden dir!
        let pay_dir = tmp.path().join("pay_nested");
        let pp = pay_dir.join(nested);
        fs::create_dir_all(pp.parent().unwrap()).unwrap();
        fs::write(&pp, "forbidden payload").unwrap();
        let ph = compute_artifact_hash(&pay_dir).unwrap();
        let scan_err =
            scan_payload_export_filter(&ledger, &pay_dir, &ph, &PayloadExportConfig::default())
                .unwrap_err();
        assert!(
            scan_err.contains("never-exported"),
            "payload scan must refuse nested '{nested}', got: {scan_err}"
        );
    }

    // 2b. `is_prefix_of_any_pattern` with `solver/**/*.rs` and `*/foo.rs` catches nested forbidden dirs.
    {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (mut req, source_tree, _) = make_export_fixture(&tmp, &mut ledger);
        fs::write(source_tree.join("solver/lib.rs"), "pub fn ok() {}").unwrap();
        fs::create_dir_all(source_tree.join("solver/sub/audit")).unwrap();
        req.allow_override = Some(vec!["solver/**/*.rs".to_string()]);
        let err = export_release_tree(&mut ledger, &pack, &req).unwrap_err();
        assert!(matches!(
            err,
            ReleaseError::ExportRefused { ref reason, .. } if reason == "never_exported_path"
        ));

        let tmp2 = TempDir::new().unwrap();
        let mut ledger2 = Ledger::open(tmp2.path()).unwrap();
        let (mut req2, source_tree2, _) = make_export_fixture(&tmp2, &mut ledger2);
        fs::write(source_tree2.join("solver/foo.rs"), "pub fn ok() {}").unwrap();
        fs::create_dir_all(source_tree2.join("streams")).unwrap();
        req2.allow_override = Some(vec!["*/foo.rs".to_string()]);
        let err2 = export_release_tree(&mut ledger2, &pack, &req2).unwrap_err();
        assert!(matches!(
            err2,
            ReleaseError::ExportRefused { ref reason, .. } if reason == "never_exported_path"
        ));
    }

    // 3. ALL symlinks in `source_tree` refused (even OUTSIDE `export.allow`!)
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (req, source_tree, _) = make_export_fixture(&tmp, &mut ledger);
        let outside_link = source_tree.join("unrelated_symlink");
        symlink(source_tree.join("solver/toy.toml"), &outside_link).unwrap();
        let err = export_release_tree(&mut ledger, &pack, &req).unwrap_err();
        assert!(matches!(
            err,
            ReleaseError::ExportRefused { ref reason, .. } if reason == "symlink_not_allowed"
        ));
    }

    // 4. `.4` decimals, shortest float representation, and M5/M6 record IDs caught!
    {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        ledger
            .append(
                "claim.added",
                "bench",
                json!({
                    "id": "c-prec",
                    "kind": "price",
                    "statement": "Fine-grained price",
                    "origin": "measured",
                    "evidence": [],
                    "class": "private",
                    "removed": "gamma",
                    "value": 0.12345,
                    "se": 0.0012,
                    "jobs": 2,
                    "pool": "gamma",
                }),
            )
            .unwrap();
        open_test_goal(&mut ledger, "goal-m5-secret", "manual", 1, 10);

        // .4 decimal in notes caught
        let (mut req4, _, _) = make_export_fixture(&tmp, &mut ledger);
        req4.mechanism_summary = "Measured gain +0.1235 in harness".to_string();
        assert!(matches!(
            export_release_tree(&mut ledger, &pack, &req4),
            Err(ReleaseError::ExportRefused { ref step, .. }) if step == "scan"
        ));

        // shortest float in notes caught
        let (mut req_short, _, _) = make_export_fixture(&tmp, &mut ledger);
        req_short.mechanism_summary = "Exact gain 0.12345 observed".to_string();
        assert!(matches!(
            export_release_tree(&mut ledger, &pack, &req_short),
            Err(ReleaseError::ExportRefused { ref step, .. }) if step == "scan"
        ));

        // M5 `goal` record ID caught in export notes AND in actuator payload scan!
        let (mut req_m5, _, _) = make_export_fixture(&tmp, &mut ledger);
        req_m5.mechanism_summary = "Optimization built for goal-m5-secret".to_string();
        assert!(matches!(
            export_release_tree(&mut ledger, &pack, &req_m5),
            Err(ReleaseError::ExportRefused { ref step, .. }) if step == "scan"
        ));

        let pay_dir = tmp.path().join("pay_m5_id");
        fs::create_dir_all(&pay_dir).unwrap();
        fs::write(
            pay_dir.join("post.txt"),
            "Refers to goal-m5-secret and 0.1235",
        )
        .unwrap();
        let ph = compute_artifact_hash(&pay_dir).unwrap();
        assert!(scan_payload_export_filter(
            &ledger,
            &pay_dir,
            &ph,
            &PayloadExportConfig::default()
        )
        .is_err());
    }

    // 5. `verify_marks`: fail closed on missing artifact row, `exact IS NULL`, `forced_on = false`,
    //    and on `included_artifacts` / `included_commits`!
    {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        let (mut req, _, _) = make_export_fixture(&tmp, &mut ledger);

        // Missing artifact row when `artifact_hash` is `Some(...)` -> refused!
        req.artifact_hash = Some("0000000000000000000000000000000000000000".to_string());
        assert!(matches!(
            export_release_tree(&mut ledger, &pack, &req),
            Err(ReleaseError::ExportRefused { ref step, ref reason, .. })
                if step == "marks" && reason == "unknown_artifact"
        ));

        // `artifact_hash: None` with `exact IS NULL` row for `commit_hash` -> refused!
        ledger
            .append(
                "artifact.built",
                "bench",
                json!({
                    "hash": "art-unchecked-null",
                    "commit": "commit-unchecked",
                    "use": "candidate",
                    "toolchain": "toy-1",
                    "flags": "release",
                }),
            )
            .unwrap();
        req.artifact_hash = None;
        req.commit_hash = "commit-unchecked".to_string();
        assert!(matches!(
            export_release_tree(&mut ledger, &pack, &req),
            Err(ReleaseError::ExportRefused { ref step, ref reason, .. })
                if step == "marks" && reason == "not_exact"
        ));

        // `included_artifacts` with `forced_on: false` -> refused!
        let (mut req_inc, _, _) = make_export_fixture(&tmp, &mut ledger);
        ledger
            .append(
                "artifact.built",
                "bench",
                json!({
                    "hash": "art-inc-bad-forced",
                    "commit": "commit-inc-bad-forced",
                    "use": "candidate",
                    "toolchain": "toy-1",
                    "flags": "release",
                }),
            )
            .unwrap();
        ledger
            .append(
                "artifact.checked",
                "bench",
                json!({
                    "hash": "art-inc-bad-forced",
                    "exact": true,
                    "checks": {"forced_on": false},
                }),
            )
            .unwrap();
        req_inc
            .included_artifacts
            .push("art-inc-bad-forced".to_string());
        assert!(matches!(
            export_release_tree(&mut ledger, &pack, &req_inc),
            Err(ReleaseError::ExportRefused { ref step, ref reason, .. })
                if step == "marks" && reason == "fallback_not_forced_on"
        ));
    }

    // 6. `collect_regular_files_map` requires `parent_tree.is_dir()` + large-file (>2000 lines)
    //    pure tail deletion preserves `changed.push(1)`!
    {
        let tmp = TempDir::new().unwrap();
        let missing_parent = tmp.path().join("does_not_exist");
        let export_tree = tmp.path().join("exp");
        fs::create_dir_all(&export_tree).unwrap();
        fs::write(export_tree.join("a.txt"), "hello\n").unwrap();
        assert!(
            compute_tree_diff(&missing_parent, &export_tree).is_err(),
            "missing parent_tree must fail closed, never be treated as empty"
        );

        let parent_big = tmp.path().join("parent_big");
        let export_big = tmp.path().join("export_big");
        fs::create_dir_all(&parent_big).unwrap();
        fs::create_dir_all(&export_big).unwrap();
        let mut lines_2100 = String::new();
        for i in 1..=2100 {
            lines_2100.push_str(&format!("line {i}\n"));
        }
        let mut lines_2050 = String::new();
        for i in 1..=2050 {
            lines_2050.push_str(&format!("line {i}\n"));
        }
        fs::write(parent_big.join("big.txt"), &lines_2100).unwrap();
        fs::write(export_big.join("big.txt"), &lines_2050).unwrap();
        let big_diff = compute_tree_diff(&parent_big, &export_big).unwrap();
        assert_eq!(
            big_diff.changed_lines_by_file.get("big.txt"),
            Some(&vec![1]),
            "pure tail deletion on >2000-line file must still require line-1 review"
        );
    }

    // 7. Finding #13: multi-byte UTF-8 matched `record_id` / text must NOT panic!
    {
        let tmp = TempDir::new().unwrap();
        let mut ledger = Ledger::open(tmp.path()).unwrap();
        // Multi-byte UTF-8 record ID (`é-id`) embedded inside a longer word (`aé-idb`) forces
        // the `while let Some(pos)` loop to advance past the matched multi-byte start char.
        ledger
            .append(
                "claim.added",
                "runner",
                json!({
                    "id": "é-id",
                    "kind": "fact",
                    "statement": "Open fact",
                    "origin": "read",
                    "evidence": [],
                    "class": "open",
                }),
            )
            .unwrap();
        let (mut req_utf8, _, _) = make_export_fixture(&tmp, &mut ledger);
        req_utf8.mechanism_summary = "Prefix a\u{00e9}-idb and clean summary".to_string();
        // Must NOT panic on UTF-8 char boundary!
        let _ = export_release_tree(&mut ledger, &pack, &req_utf8).unwrap();

        let pay_dir = tmp.path().join("pay_utf8");
        fs::create_dir_all(&pay_dir).unwrap();
        fs::write(pay_dir.join("post.txt"), "Prefix a\u{00e9}-idb ok").unwrap();
        let ph = compute_artifact_hash(&pay_dir).unwrap();
        scan_payload_export_filter(&ledger, &pay_dir, &ph, &PayloadExportConfig::default())
            .unwrap();
    }
}

// ===========================================================================
// Finding #6: `blocks.rs` judge_version staleness, unparseable `at_source`,
//             and cross-goal relation isolation
// ===========================================================================

#[test]
fn finding_06_judge_upgrade_staleness_malformed_at_source_and_goal_isolation() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    open_test_goal(&mut ledger, "g-alpha", "manual", 5, 50);
    open_test_goal(&mut ledger, "g-beta", "manual", 5, 50);

    // Lock judge v1 for g-alpha.
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({
                "id": "j-alpha-1",
                "goal": "g-alpha",
                "version": 1,
                "kind": "blocks",
                "state": "locked",
                "lock_hash": "lock-hash-alpha-v1",
            }),
        )
        .unwrap();

    let t0 = ts("2027-02-01T00:00:00Z");
    let mut horizons = BTreeMap::new();
    horizons.insert("follows_24h".to_string(), HORIZON_24H_S);

    // Record 20 clean paired predictions + observations under judge v1 for g-alpha.
    for i in 0..20_i64 {
        let aid = format!("a-v1-{i}");
        let ph = format!("payload-v1-{i:04}");
        let pred_t = t0 + Duration::days(i);
        let obs_t = pred_t + Duration::seconds(HORIZON_24H_S);
        let lx = 20.0 + (i as f64) * 1.5;
        let y = 1.25 * lx + 2.0 + if i % 2 == 0 { 0.3 } else { -0.3 };

        stage_action(
            &mut ledger,
            "release",
            &StageActionRequest {
                id: aid.clone(),
                goal: "g-alpha".to_string(),
                action_type: "post".to_string(),
                mode: Some(ActionMode::Manual),
                payload_hash: ph.clone(),
                job: None,
                slot: Some(i),
                block_hash: None,
                canary: false,
                canary_guard: None,
            },
        )
        .unwrap();
        record_action_prediction(
            &mut ledger,
            "bench",
            &ActionPrediction {
                action_id: aid.clone(),
                payload_hash: ph,
                goal: "g-alpha".to_string(),
                metric: "follows_24h".to_string(),
                local_metric: Some("predicted_follows".to_string()),
                local_value: Some(lx),
                predicted_mean: lx,
                predicted_error: 5.0,
                predicted_at: pred_t,
                relation_fitted: false,
            },
        )
        .unwrap();
        record_observation(
            &mut ledger,
            "watcher",
            &format!("obs-v1-{i}"),
            &ObserveReading {
                metric: "follows_24h".to_string(),
                value: y,
                at_source: Some(obs_t.to_rfc3339()),
                horizon_s: Some(HORIZON_24H_S),
                action: Some(aid),
            },
            "interface",
            &horizons,
            Some(pred_t),
            None,
        )
        .unwrap();
    }

    // Add one observation with UNPARSEABLE `at_source` -> MUST be skipped, never fabricated!
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-bad-ts".to_string(),
            goal: "g-alpha".to_string(),
            action_type: "post".to_string(),
            mode: Some(ActionMode::Manual),
            payload_hash: "payload-bad-ts".to_string(),
            job: None,
            slot: Some(99),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    )
    .unwrap();
    record_action_prediction(
        &mut ledger,
        "bench",
        &ActionPrediction {
            action_id: "a-bad-ts".to_string(),
            payload_hash: "payload-bad-ts".to_string(),
            goal: "g-alpha".to_string(),
            metric: "follows_24h".to_string(),
            local_metric: Some("predicted_follows".to_string()),
            local_value: Some(30.0),
            predicted_mean: 30.0,
            predicted_error: 5.0,
            predicted_at: t0 + Duration::days(21),
            relation_fitted: false,
        },
    )
    .unwrap();
    ledger
        .append(
            "observation.recorded",
            "watcher",
            json!({
                "id": "obs-bad-ts",
                "metric": "follows_24h",
                "value": 999.0,
                "source": "interface",
                "action": "a-bad-ts",
                "at_source": "NOT-A-VALID-TIMESTAMP",
                "horizon_s": HORIZON_24H_S,
                "unexplained": false,
            }),
        )
        .unwrap();

    // Collecting points skips the malformed `at_source` observation (20 points, NOT 21!).
    let pts_v1 = collect_relation_points_for_goal(
        &ledger,
        "g-alpha",
        "predicted_follows",
        "follows_24h",
        1,
        None,
    )
    .unwrap();
    assert_eq!(pts_v1.len(), 20);
    assert!(pts_v1.iter().all(|p| p.judge_version == 1));

    let cfg_v1 = RelationConfig {
        id_prefix: "rel".to_string(),
        lineage: "main".to_string(),
        evaluator_id: "world".to_string(),
        from_metric: "predicted_follows".to_string(),
        to_metric: "follows_24h".to_string(),
        min_points: 20,
        max_age_s: 90 * HORIZON_24H_S,
        judge_version: 1,
    };
    let fit_v1 = update_relation_for_goal(
        &mut ledger,
        &cfg_v1,
        "cal-alpha-v1",
        Some("g-alpha"),
        &pts_v1,
        (t0 + Duration::days(21)).timestamp(),
    )
    .unwrap();
    assert_eq!(fit_v1.state, RelationState::Proven);

    // Upgrade judge to v2 -> historical points MUST keep `judge_version == 1` so staleness fires!
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({
                "id": "j-alpha-2",
                "goal": "g-alpha",
                "version": 2,
                "kind": "blocks",
                "state": "locked",
                "lock_hash": "lock-hash-alpha-v2",
                "supersedes": "j-alpha-1",
            }),
        )
        .unwrap();
    let pts_after_upgrade =
        collect_relation_points_from_ledger(&ledger, "predicted_follows", "follows_24h", 2, None)
            .unwrap();
    assert_eq!(pts_after_upgrade.len(), 20);
    assert!(
        pts_after_upgrade.iter().all(|p| p.judge_version == 1),
        "historical points must retain judge_version=1, not be overwritten with caller's 2"
    );
    let mut cfg_v2 = cfg_v1.clone();
    cfg_v2.judge_version = 2;
    let fit_v2 = update_relation(
        &mut ledger,
        &cfg_v2,
        "cal-alpha-v2",
        &pts_after_upgrade,
        (t0 + Duration::days(22)).timestamp(),
    )
    .unwrap();
    assert_eq!(
        fit_v2.state,
        RelationState::Stale,
        "judge upgrade v1 -> v2 MUST mark relation Stale"
    );

    // Cross-goal isolation: bind a `Proven` forecast relation (`follows_24h -> net_subscribers_90d`)
    // to `g-alpha`; `build_goal_show_report` for `g-beta` MUST NOT inherit `g-alpha`'s relation!
    let forecast_cfg = RelationConfig {
        id_prefix: "rel".to_string(),
        lineage: "main".to_string(),
        evaluator_id: "world".to_string(),
        from_metric: "follows_24h".to_string(),
        to_metric: "net_subscribers_90d".to_string(),
        min_points: 20,
        max_age_s: 90 * HORIZON_24H_S,
        judge_version: 1,
    };
    let fit_forecast = update_relation_for_goal(
        &mut ledger,
        &forecast_cfg,
        "cal-alpha-forecast",
        Some("g-alpha"),
        &pts_v1,
        (t0 + Duration::days(21)).timestamp(),
    )
    .unwrap();
    assert_eq!(fit_forecast.state, RelationState::Proven);

    let show_alpha = build_goal_show_report(&ledger, "g-alpha", None, Some(0.82)).unwrap();
    assert_eq!(show_alpha.forecast_state, RelationState::Proven);
    assert_eq!(show_alpha.forecast_chance, Some(0.82));

    let show_beta = build_goal_show_report(&ledger, "g-beta", None, Some(0.82)).unwrap();
    assert_eq!(
        show_beta.forecast_state,
        RelationState::Unproven,
        "g-alpha's proven relation must NEVER leak into g-beta's goal show report"
    );
    assert!(show_beta.forecast_chance.is_none());
    assert!(show_beta.relations.is_empty());
}

// ===========================================================================
// Finding #10: `rule.rs` (N - G DoF, all-rider zero diff) & `controller.rs`
//              (live public_runs refresh, finalize_post_release guards, bar_moved alert)
// ===========================================================================

#[test]
fn finding_10_statistical_and_post_release_fixes() {
    let now = ts("2027-02-01T12:00:00Z");

    // 1. `estimate_official_spread_and_bad_draw` uses N - G DoF:
    //    10 trees × 2 runs with [m - 0.5, m + 0.5] each -> true within-tree SD = sqrt(0.5).
    let mut runs = Vec::new();
    for g in 0..10 {
        let base = 1500.0 + (g as f64) * 3.0;
        for (j, delta) in [-0.5_f64, 0.5_f64].iter().enumerate() {
            runs.push(OfficialRunObservation {
                item_id: format!("o-{g}-{j}"),
                tree: format!("tree-{g}"),
                filed_at: now - Duration::minutes(30),
                scored_at: Some(now - Duration::minutes(10)),
                score: Some(base + delta),
                ours: false,
                conditions: BTreeMap::new(),
            });
        }
    }
    let (s_official, bad_rate, n_scored) =
        estimate_official_spread_and_bad_draw(&runs, &BTreeMap::new(), 3.0).unwrap();
    let expected_sd = 0.5_f64.sqrt(); // sqrt(10 * 0.5 / (20 - 10)) = sqrt(0.5) ≈ 0.70710678
    assert_eq!(n_scored, 20);
    assert_eq!(bad_rate, 0.0);
    assert!(
        (s_official - expected_sd).abs() < 1e-9,
        "expected N-G pooled SD {expected_sd:.6}, got {s_official:.6}"
    );

    // 2. `evaluate_release_rule` zeroes `measured_diff` when ALL pieces are `is_rider: true`.
    let mut rider_only = make_rule_input("tree-riders", 2.5, now);
    rider_only.pieces = vec![
        PieceContribution {
            piece_id: "r1".to_string(),
            verdict_id: Some("v1".to_string()),
            is_rider: true,
            measured_gain: 1.5,
        },
        PieceContribution {
            piece_id: "r2".to_string(),
            verdict_id: Some("v2".to_string()),
            is_rider: true,
            measured_gain: 1.0,
        },
    ];
    let rider_dec = evaluate_release_rule(&rider_only).unwrap();
    assert!(
        (rider_dec.m_now - rider_only.parent_official_mean).abs() < 1e-9,
        "all-rider tree must zero measured_diff: m_now={}, parent={}",
        rider_dec.m_now,
        rider_only.parent_official_mean
    );

    // 3. `ReleaseController::try_send` ALWAYS refreshes `public_runs` from live `backend.read(now)`.
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let pack = Pack::load(&toy_pack_dir(), None).unwrap();
    let (req, _, _) = make_export_fixture(&tmp, &mut ledger);
    let staged = export_release_tree(&mut ledger, &pack, &req).unwrap();
    let rec = stage_release(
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
            predicted_mean: None,
            prediction_error: None,
            calibration_id: None,
            initial_chance: None,
        },
    )
    .unwrap();
    let mut server = MockOfficialServer::new(
        1501.5,
        0.5,
        vec![OfficialListItem {
            id: "o-live-rival".to_string(),
            tree: "rival-live".to_string(),
            parent: None,
            filed_at: (now - Duration::minutes(15)).to_rfc3339(),
            state: "scored".to_string(),
            score: Some(1502.2),
            scored_at: Some((now - Duration::minutes(5)).to_rfc3339()),
            ours: false,
            mechanism: None,
            conditions: BTreeMap::new(),
        }],
    );
    let mut ctrl = ReleaseController::new(ControllerConfig {
        min_seconds_between_calls: 0,
        ..ControllerConfig::default()
    });
    let mut pre_pop = make_rule_input(&staged.tree_hash, 2.5, now);
    pre_pop.hazard_override = None;
    pre_pop.public_runs = vec![OfficialRunObservation {
        item_id: "o-stale-caller".to_string(),
        tree: "stale".to_string(),
        filed_at: now - Duration::minutes(10),
        scored_at: Some(now - Duration::minutes(5)),
        score: Some(1501.0),
        ours: false,
        conditions: BTreeMap::new(),
    }];
    let out = ctrl
        .try_send(
            &mut ledger,
            &mut server,
            &rec.id,
            &staged.staged_tree_dir,
            &staged.notes_path,
            pre_pop,
            2,
            now,
            None,
        )
        .unwrap();
    let dec = match out {
        SendOutcome::BlockedByGuard {
            decision: Some(d), ..
        } => d,
        other => panic!("expected BlockedByGuard(guard_1_approval) with decision, got {other:?}"),
    };
    assert_eq!(
        dec.provenance.field_item_ids,
        vec!["o-live-rival".to_string()],
        "public_runs must always be refreshed from live backend.read, never stale caller data"
    );

    // 4. `finalize_post_release` rejects non-Accepted releases and `score: None`!
    let wait_scored = OfficialWaitResponse {
        id: "o-201".to_string(),
        state: "scored".to_string(),
        score: Some(1503.0),
        promoted: true,
        conditions: BTreeMap::new(),
    };
    assert!(
        finalize_post_release(
            &mut ledger,
            &rec.id,
            &staged.report,
            &[],
            &wait_scored,
            &[],
            "main",
            "eval-1",
            1503.0,
            0.3,
            Some("x1"),
        )
        .is_err(),
        "finalize_post_release must refuse a Staged (non-Accepted) release"
    );

    // Approve & accept, then try `finalize_post_release` with `score: None` -> refused!
    approve_tree(
        &mut ledger,
        "owner",
        &rec.id,
        &staged.tree_hash,
        now + Duration::hours(2),
        None,
        now,
    )
    .unwrap();
    let accepted = ctrl
        .try_send(
            &mut ledger,
            &mut server,
            &rec.id,
            &staged.staged_tree_dir,
            &staged.notes_path,
            make_rule_input(&staged.tree_hash, 2.5, now + Duration::seconds(5)),
            2,
            now + Duration::seconds(5),
            None,
        )
        .unwrap();
    let oid = match accepted {
        SendOutcome::Accepted { official_id, .. } => official_id,
        other => panic!("expected Accepted, got {other:?}"),
    };
    let wait_unscored = OfficialWaitResponse {
        id: oid,
        state: "running".to_string(),
        score: None,
        promoted: false,
        conditions: BTreeMap::new(),
    };
    assert!(
        finalize_post_release(
            &mut ledger,
            &rec.id,
            &staged.report,
            &[],
            &wait_unscored,
            &[],
            "main",
            "eval-1",
            1503.0,
            0.3,
            Some("x1"),
        )
        .is_err(),
        "finalize_post_release must refuse official_result.score == None"
    );

    // 5. `handle_bar_moved` strips private `distance` and pool name from `alert.sent`!
    let report = handle_bar_moved(
        Some(&mut ledger),
        1501.5,
        0.5,
        1503.5,
        1.0,
        1502.0,
        &[ConfirmedStackEntry {
            piece_id: "p1".into(),
            value: 0.9,
            base: "b1".into(),
        }],
        &[OpenPool {
            name: "secret-pool-omega".into(),
            measured_size: 0.8,
            stale: false,
        }],
    )
    .unwrap();
    assert!((report.distance - 2.5).abs() < 1e-9);
    assert_eq!(
        report
            .switch_largest_pool_lane_to_structural_rewrite
            .as_deref(),
        Some("secret-pool-omega")
    );
    let bar_alert = ledger
        .all_events()
        .unwrap()
        .into_iter()
        .rfind(|e| {
            e.event_type == "alert.sent"
                && e.data.get("code").and_then(|v| v.as_str()) == Some("bar_moved")
        })
        .expect("bar_moved alert");
    assert!(bar_alert.data.get("distance").is_none());
    assert!(bar_alert.data.get("structural_rewrite_lane").is_none());
    let alert_str = serde_json::to_string(&bar_alert.data).unwrap();
    assert!(!alert_str.contains("secret-pool-omega"));
}

// ===========================================================================
// Finding #12: `approve_block` records `control.changed` for canaries in block
// ===========================================================================

#[test]
fn finding_12_approve_block_records_canary_control_changed() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    let now = ts("2027-02-01T12:00:00Z");

    let ph1 = "1111111111111111111111111111111111111111111111111111111111111111".to_string();
    let ph2 = "2222222222222222222222222222222222222222222222222222222222222222".to_string();
    let bh = compute_block_hash(&[ph1.clone(), ph2.clone()]);

    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-blk-1".to_string(),
            goal: "g12".to_string(),
            action_type: "post".to_string(),
            mode: Some(ActionMode::Manual),
            payload_hash: ph1.clone(),
            job: Some("j1".to_string()),
            slot: Some(1),
            block_hash: Some(bh.clone()),
            canary: false,
            canary_guard: None,
        },
    )
    .unwrap();
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-blk-canary".to_string(),
            goal: "g12".to_string(),
            action_type: "post".to_string(),
            mode: Some(ActionMode::Manual),
            payload_hash: ph2.clone(),
            job: Some("j1".to_string()),
            slot: Some(2),
            block_hash: Some(bh.clone()),
            canary: true,
            canary_guard: Some("guard_1".to_string()),
        },
    )
    .unwrap();

    approve_block(
        &mut ledger,
        "owner",
        &bh,
        &["a-blk-1".to_string(), "a-blk-canary".to_string()],
        &[ph1, ph2],
        now + Duration::hours(4),
        now,
    )
    .unwrap();

    let canary_state = ledger
        .get_state(&format!("{APPROVAL_CANARY_PREFIX}a-blk-canary"))
        .unwrap()
        .expect("approve_block must record approval_canary:<id> in control.changed");
    assert_eq!(
        canary_state.get("owner_approved").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert!(ledger
        .get_state(&format!("{APPROVAL_CANARY_PREFIX}a-blk-1"))
        .unwrap()
        .is_none());
}

// ===========================================================================
// Finding #15: `load_prediction_table` preserves completed rows
// ===========================================================================

#[test]
fn finding_15_load_prediction_table_preserves_completed_row() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();

    record_prediction(
        &mut ledger,
        "release",
        "tree-same",
        "main",
        "eval-1",
        1502.0,
        0.5,
        Some("x1"),
        None,
    )
    .unwrap();
    record_prediction_result(
        &mut ledger,
        "release",
        "tree-same",
        "main",
        "eval-1",
        1502.0,
        0.5,
        Some("x1"),
        None,
        1502.2,
        2,
        json!({"queue_before": 0}),
    )
    .unwrap();
    // Later incomplete prediction sharing `(tree-same, None)` MUST NOT overwrite completed row!
    record_prediction(
        &mut ledger,
        "release",
        "tree-same",
        "main",
        "eval-1",
        1505.0,
        0.8,
        Some("x2"),
        None,
    )
    .unwrap();

    let table = load_prediction_table(&ledger).unwrap();
    assert_eq!(table.rows.len(), 1);
    assert_eq!(table.completed_count, 1);
    assert_eq!(table.covered_count, 1);
    assert_eq!(table.rows[0].official_mean, Some(1502.2));
    assert_eq!(table.rows[0].official_runs, Some(2));
}
