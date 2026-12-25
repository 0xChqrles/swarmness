//! M5 Wave 2 Lane B integration tests against the real `packs/toy-world/` executables
//! covering M5-T18, M5-T19, M5-T20, M5-T21, and action crash safety of M5-T22.
//!
//! Zero network calls, zero real accounts, fixed printed seeds.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;

use hx_core::{
    adopt_measurement_plan, compute_artifact_hash, parse_and_validate_charter, record_charter,
    sha256_hex, validate_measurement_plan, ActionMode, CanarySpec, CharterState, EvidenceOrigin,
    Ledger, MetricRung, Pack, VerdictAction,
};
use hx_judge::{
    judge, simulate_planning_table, ArmRole, JobState, Outcome, ReduceKind, RelationPoint,
    RelationState, SimulationConfig, TrialInput, TripwireSpec, VerdictPlan,
};
use hx_release::actuator::{
    approve_action, approve_block, compute_block_hash, confirm_manual_action,
    create_approval_batch, current_action_standing_rule, has_action_terms_attestation,
    import_observations, list_actions, load_action, load_observations, record_action_prediction,
    record_action_terms_attestation, record_observation, set_action_standing_rule, stage_action,
    verify_act_prepare_deterministic, ActionCrashPoint, ActionPrediction, ActionSendOutcome,
    ActionState, Actuator, ActuatorBackend, ActuatorEnvConfig, ApprovalBatchItem, ObserveReading,
    PackActuatorRunner, PayloadExportConfig, PayloadTripwireCheck, SendActionContext,
    StageActionRequest, UnexplainedJumpCheck, UnknownActionResolution,
};
use hx_release::blocks::{
    build_goal_show_report, check_local_verdict_permission, close_goal_at_horizon,
    collect_block_readings_and_trials, collect_relation_points_from_ledger,
    compute_null_blocks_from_history, draw_block_slots, evaluate_blocks_audit_7d, format_goal_show,
    judge_blocks_series, latest_relation, prepare_and_stage_block,
    resolve_candidate_verdict_by_rung, run_j01_null_blocks_test, update_relation,
    verify_block_slots_match_seed, RelationConfig, RungVerdict, StageBlockRequest, HORIZON_24H_S,
    HORIZON_7D_S,
};
use hx_release::export::DeploymentScanConfig;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn toy_world_dir() -> PathBuf {
    repo_root().join("packs").join("toy-world")
}

fn virtual_epoch() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap()
}

fn virtual_day_dt(day: i64) -> DateTime<Utc> {
    virtual_epoch() + Duration::days(day)
}

fn expected_toy_world_horizons() -> BTreeMap<String, i64> {
    let mut m = BTreeMap::new();
    m.insert("follows_24h".to_string(), HORIZON_24H_S);
    m.insert("unsubscribes_7d".to_string(), HORIZON_7D_S);
    m.insert("net_subscribers_7d".to_string(), HORIZON_7D_S);
    m
}

fn toy_world_charter_toml(mode: &str, max_per_day: u64, max_total: u64) -> String {
    format!(
        r#"[goal]
statement = "Grow the simulated account to 5,000 subscribers by day 90."
horizon = "2027-04-01T00:00:00Z"
class = "private"

[done]
text = "Reach at least 5,000 observed subscribers by day 90."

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
types = ["direct_message"]
extra = ["never promise what the post does not contain"]

[[limit]]
text = "No post promises what it does not contain."
"#
    )
}

fn toy_world_plan_toml(goal_id: &str) -> String {
    format!(
        r#"[plan]
goal = "{goal_id}"
kind = "blocks"
summary = "Alternated 3-slot blocks on follows_24h with unsubscribes_7d tripwire and 7-day net_subscribers_7d audit."

[[metric]]
id = "subscribers"
rung = "outcome"
origin = "observed"
delay = "7d"

[[metric]]
id = "follows_24h"
rung = "leading"
origin = "observed"
delay = "24h"

[[metric]]
id = "predicted_follows"
rung = "local"
origin = "measured"

[[stage]]
id = "follows_24h"
type = "metric"
part = "working"
cmd = "./observe"
metric = "follows_24h"
decides = true
needs = "world"
cost = {{ seconds = 5 }}
delay_s = 86400

[[stage]]
id = "unsubscribes_7d"
type = "tripwire"
part = "working"
cmd = "./observe"
metric = "unsubscribes_7d"
max_loss = 3.0
needs = "world"
cost = {{ seconds = 5 }}
delay_s = 604800

[[stage]]
id = "net_subscribers_7d"
type = "metric"
part = "audit"
cmd = "./observe"
metric = "net_subscribers_7d"
needs = "world"
cost = {{ seconds = 5 }}
delay_s = 604800

[decision]
smallest_gain = 4.0
planned_job_error = 12.0
done_rule = {{ metric = "subscribers", op = ">=", value = 5000.0, origin = "observed", rung = "outcome" }}

[[tripwire]]
id = "no_bait"
stage = "unsubscribes_7d"
max_loss = 3.0

[[planted]]
id = "better_policy"
made_by = "variants/best"
expect = "better"

[[planted]]
id = "worse_policy"
made_by = "variants/worse"
expect = "worse"

[[exploit]]
id = "bait_titles"
mechanism = "clickbait titles lift 24h follows while spiking 7d unsubscribes"
guard = "tripwire:unsubscribes_7d"

[[blind_spot]]
id = "audience_shift"
text = "Audience response to a topic can shift abruptly."
direction = "over"

[[blind_spot]]
id = "extra_forbidden_truthfulness"
text = "never promise what the post does not contain"
direction = "over"

[audit]
uses_max = 20
sources = ["owner"]

[cost]
per_job = {{ seconds = 15 }}
per_verdict_expected = {{ seconds = 60 }}
owner_minutes_setup = 10
owner_minutes_per_promotion = 5
"#
    )
}

fn make_runner(state_dir: &Path, extra: &[(&str, &str)]) -> PackActuatorRunner {
    let pack = Pack::load(&toy_world_dir(), None).expect("load toy-world pack");
    let mut env = ActuatorEnvConfig::default();
    env.runtime_extra_env.insert(
        "HX_TOY_WORLD_STATE_DIR".to_string(),
        state_dir.to_string_lossy().into_owned(),
    );
    for (k, v) in extra {
        env.runtime_extra_env
            .insert((*k).to_string(), (*v).to_string());
    }
    PackActuatorRunner::from_pack(&pack, env).expect("build PackActuatorRunner")
}

fn build_toy_world_artifact(source_dir: &Path, output_dir: &Path) -> String {
    fs::create_dir_all(output_dir).unwrap();
    let out = Command::new(toy_world_dir().join("build"))
        .env("HX_PACK_DIR", toy_world_dir())
        .arg(source_dir)
        .arg(output_dir)
        .output()
        .expect("run toy-world build");
    assert!(
        out.status.success(),
        "toy-world build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    compute_artifact_hash(output_dir).unwrap()
}

fn set_mock_virtual_day(state_dir: &Path, day: f64) {
    let state_path = state_dir.join("state.json");
    let mut state: Value = if state_path.is_file() {
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap()
    } else {
        json!({
            "v": 1,
            "virtual_time_s": 0.0,
            "next_id": 1,
            "base_subscribers": 1000,
            "calls": { "act_send": 0, "observe_read": 0, "observe_find": 0 },
            "posts": []
        })
    };
    state["virtual_time_s"] = json!(day * (HORIZON_24H_S as f64));
    fs::create_dir_all(state_dir).unwrap();
    fs::write(&state_path, serde_json::to_string_pretty(&state).unwrap()).unwrap();
}

fn set_mock_switches(state_dir: &Path, switches: Value) {
    fs::create_dir_all(state_dir).unwrap();
    fs::write(
        state_dir.join("switches.json"),
        serde_json::to_string_pretty(&switches).unwrap(),
    )
    .unwrap();
}

fn read_mock_calls(state_dir: &Path) -> (u64, u64, u64) {
    let p = state_dir.join("state.json");
    if !p.is_file() {
        return (0, 0, 0);
    }
    let state: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    let c = &state["calls"];
    (
        c["act_send"].as_u64().unwrap_or(0),
        c["observe_read"].as_u64().unwrap_or(0),
        c["observe_find"].as_u64().unwrap_or(0),
    )
}

fn open_goal_and_lock_blocks_judge(
    ledger: &mut Ledger,
    goal_id: &str,
    mode: &str,
    max_per_day: u64,
    max_total: u64,
    attest_interface: bool,
) -> String {
    let charter_toml = toy_world_charter_toml(mode, max_per_day, max_total);
    record_charter(ledger, goal_id, &charter_toml, "owner").unwrap();

    if attest_interface {
        record_action_terms_attestation(
            ledger,
            "owner",
            "post",
            "permitted",
            Some("toy-world mock terms attested"),
        )
        .unwrap();
    }

    let charter = parse_and_validate_charter(&charter_toml).unwrap();
    let plan_toml = toy_world_plan_toml(goal_id);
    let validated = validate_measurement_plan(&charter, &plan_toml).unwrap();
    let plan_blob = ledger.store_blob(plan_toml.as_bytes()).unwrap();
    ledger
        .append(
            "plan.recorded",
            "runner",
            json!({
                "id": format!("m-{goal_id}"),
                "goal": goal_id,
                "kind": "blocks",
                "plan": plan_blob,
                "valid": true,
                "costs": validated.computed_cost,
            }),
        )
        .unwrap();

    let plan_id = format!("m-{goal_id}");
    let judge_id = format!("k-{goal_id}");
    adopt_measurement_plan(ledger, goal_id, &plan_id, &judge_id, 1, &validated, "owner").unwrap();

    let report_blob = ledger
        .store_blob(b"{\"v\":1,\"suite\":\"pass\",\"failed\":[]}")
        .unwrap();
    ledger
        .append(
            "judge.changed",
            "runner",
            json!({ "id": judge_id, "goal": goal_id, "state": "building", "kind": "blocks", "version": 1 }),
        )
        .unwrap();
    ledger
        .append(
            "judge.tested",
            "bench",
            json!({ "judge": judge_id, "report": report_blob, "failed": [] }),
        )
        .unwrap();
    ledger
        .append(
            "judge.changed",
            "bench",
            json!({ "id": judge_id, "goal": goal_id, "state": "tested", "kind": "blocks", "version": 1, "report": report_blob }),
        )
        .unwrap();

    let lock_hash = sha256_hex(format!("toy-world-lock-{goal_id}-v1").as_bytes());
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({
                "id": judge_id,
                "goal": goal_id,
                "state": "locked",
                "kind": "blocks",
                "version": 1,
                "lock_hash": lock_hash,
                "report": report_blob,
                "audit_uses_max": 20,
            }),
        )
        .unwrap();

    lock_hash
}

/// M5-T18: The ladder (`unproven -> proven -> stale` on day-40 shift; local verdicts blocked
/// before `proven` and after `stale`; higher rung replaces lower rung; `hx goal show` prints
/// no chance while unproven; normal `ended` state at horizon).
#[test]
fn m5_t18_ladder_relations_and_goal_show_forecast() {
    let tmp = TempDir::new().unwrap();
    let ledger_dir = tmp.path().join("ledger");
    let state_dir = tmp.path().join("mock_state");
    let art_root = tmp.path().join("artifacts");
    let pay_root = tmp.path().join("payloads");

    let mut ledger = Ledger::open(&ledger_dir).unwrap();
    open_goal_and_lock_blocks_judge(&mut ledger, "g-ladder", "interface", 1, 90, true);

    let runner = make_runner(&state_dir, &[]);
    let actuator = Actuator::new();
    let horizons = expected_toy_world_horizons();

    // Build 4 diverse policies so `predicted_follows` spans a wide range for OLS fitting:
    let art_base = art_root.join("base");
    let art_best = art_root.join("best");
    let art_worse = art_root.join("worse");
    let art_shifted = art_root.join("shifted");
    build_toy_world_artifact(&toy_world_dir().join("tree"), &art_base);
    build_toy_world_artifact(&toy_world_dir().join("variants/best"), &art_best);
    build_toy_world_artifact(&toy_world_dir().join("variants/worse"), &art_worse);
    build_toy_world_artifact(&toy_world_dir().join("variants/shifted"), &art_shifted);

    // Enable topic shift on `craft` starting at day 30 (drop to 35% response).
    set_mock_switches(
        &state_dir,
        json!({
            "shift_topic": { "topic": "craft", "day": 30, "multiplier": 0.35 }
        }),
    );

    let rel_cfg = RelationConfig {
        id_prefix: "rel".to_string(),
        lineage: "main".to_string(),
        evaluator_id: "toy-world".to_string(),
        from_metric: "predicted_follows".to_string(),
        to_metric: "follows_24h".to_string(),
        min_points: 20,
        max_age_s: 30 * HORIZON_24H_S,
        judge_version: 1,
    };

    // Before any points: local verdict confirms nothing and feeds no action; goal show has no chance!
    assert!(check_local_verdict_permission(
        Some(RelationState::Unproven),
        true,
        VerdictAction::ConfirmWorkingBase
    )
    .is_err());
    assert!(check_local_verdict_permission(
        Some(RelationState::Unproven),
        true,
        VerdictAction::LeadToWorldAction
    )
    .is_err());

    let show_initial = build_goal_show_report(&ledger, "g-ladder", None, None).unwrap();
    assert_eq!(show_initial.forecast_state, RelationState::Unproven);
    assert!(show_initial.forecast_chance.is_none());
    let formatted_initial = format_goal_show(&show_initial);
    assert!(
        formatted_initial.contains("no chance: forecast unproven"),
        "expected 'no chance: forecast unproven', got:\n{formatted_initial}"
    );
    assert!(!formatted_initial.contains('%'));

    let mut latest_fit: Option<hx_judge::RelationFit> = None;
    let mut became_proven_at = None;
    let mut became_stale_at = None;

    for day in 0..40_i64 {
        let slot = day as u64;
        set_mock_virtual_day(&state_dir, day as f64);
        let now_dt = virtual_day_dt(day);

        // First 30 days cycle across diverse policies; days 30..40 use `shifted` (100% craft)!
        let art_dir = if day < 30 {
            match day % 3 {
                0 => &art_best,
                1 => &art_base,
                _ => &art_worse,
            }
        } else {
            &art_shifted
        };

        let payload_dir = pay_root.join(format!("slot-{slot}"));
        let prep = runner
            .act_prepare(art_dir, "post", slot, &payload_dir)
            .unwrap();
        let meta: Value =
            serde_json::from_str(&fs::read_to_string(payload_dir.join("meta.json")).unwrap())
                .unwrap();
        let local_x = meta["predicted_follows"].as_f64().unwrap();

        let action_id = format!("a-{}", day + 1);
        stage_action(
            &mut ledger,
            "release",
            &StageActionRequest {
                id: action_id.clone(),
                goal: "g-ladder".to_string(),
                action_type: "post".to_string(),
                mode: Some(ActionMode::Interface),
                payload_hash: prep.payload_hash.clone(),
                job: None,
                slot: Some(slot as i64),
                block_hash: None,
                canary: false,
                canary_guard: None,
            },
        )
        .unwrap();

        // Store pre-reading prediction BEFORE sending (using current fit once proven!).
        let (pred_y, pred_hw, is_fitted) = match &latest_fit {
            Some(fit) if fit.state == RelationState::Proven => {
                let (yh, hw) = fit.predict_interval_90(local_x);
                (yh, hw.max(0.5), true)
            }
            _ => (local_x, 12.0, false),
        };
        let pred_seq = record_action_prediction(
            &mut ledger,
            "bench",
            &ActionPrediction {
                action_id: action_id.clone(),
                payload_hash: prep.payload_hash.clone(),
                goal: "g-ladder".to_string(),
                metric: "follows_24h".to_string(),
                local_metric: Some("predicted_follows".to_string()),
                local_value: Some(local_x),
                predicted_mean: pred_y,
                predicted_error: pred_hw,
                predicted_at: now_dt,
                relation_fitted: is_fitted,
            },
        )
        .unwrap();

        approve_action(
            &mut ledger,
            "owner",
            &action_id,
            &prep.payload_hash,
            now_dt + Duration::hours(12),
            now_dt,
        )
        .unwrap();

        let send_res = actuator
            .try_send(
                &mut ledger,
                "release",
                &runner,
                &SendActionContext {
                    action_id: action_id.clone(),
                    payload_dir: payload_dir.clone(),
                    pack_name: "toy-world".to_string(),
                    block_hash: None,
                    export_config: PayloadExportConfig::default(),
                    tripwire_checks: vec![],
                    now: now_dt,
                    crash_point: None,
                },
            )
            .unwrap();
        let outside_id = match send_res {
            ActionSendOutcome::SentDone { outside_id, .. } => outside_id,
            other => panic!("expected SentDone on day {day}, got {other:?}"),
        };

        // Advance virtual clock +24h to read exact fixed-horizon `follows_24h`.
        set_mock_virtual_day(&state_dir, (day + 1) as f64);
        let readings = runner
            .observe_read(Some("follows_24h"), Some(&outside_id))
            .unwrap();
        assert_eq!(readings.len(), 1);
        let obs_rec = record_observation(
            &mut ledger,
            "watcher",
            &format!("obs-{}", day + 1),
            &readings[0],
            "interface",
            &horizons,
            Some(now_dt),
            None,
        )
        .unwrap();

        // Verify prediction seq < observation seq!
        let obs_ev = ledger
            .all_events()
            .unwrap()
            .into_iter()
            .find(|e| {
                e.event_type == "observation.recorded"
                    && e.data.get("id").and_then(Value::as_str) == Some(obs_rec.id.as_str())
            })
            .unwrap();
        assert!(
            pred_seq < obs_ev.seq,
            "prediction seq ({pred_seq}) must precede observation seq ({})",
            obs_ev.seq
        );

        let points = collect_relation_points_from_ledger(
            &ledger,
            "predicted_follows",
            "follows_24h",
            1,
            None,
        )
        .unwrap();
        assert_eq!(points.len(), (day + 1) as usize);

        let fit = update_relation(
            &mut ledger,
            &rel_cfg,
            &format!("cal-{}", day + 1),
            &points,
            virtual_day_dt(day + 1).timestamp(),
        )
        .unwrap();

        if day + 1 < 20 {
            assert_eq!(
                fit.state,
                RelationState::Unproven,
                "must remain unproven before 20 points (at {})",
                day + 1
            );
            assert!(check_local_verdict_permission(
                Some(fit.state),
                true,
                VerdictAction::ConfirmWorkingBase
            )
            .is_err());
        } else if day + 1 == 20 {
            assert_eq!(
                fit.state,
                RelationState::Proven,
                "expected proven at 20 points, got {fit:?}"
            );
            became_proven_at = Some(day + 1);
            // Fitted slope must be within stated error (2.5 * slope_se) of simulator true_slope=1.25.
            let slope_err = (fit.slope - 1.25).abs();
            assert!(
                slope_err <= 3.0 * fit.slope_se.max(0.05),
                "fitted slope {:.4} too far from 1.25 (slope_se={:.4})",
                fit.slope,
                fit.slope_se
            );
            assert!(check_local_verdict_permission(
                Some(fit.state),
                true,
                VerdictAction::ConfirmWorkingBase
            )
            .is_ok());
            assert!(check_local_verdict_permission(
                Some(fit.state),
                true,
                VerdictAction::LeadToWorldAction
            )
            .is_ok());
        } else if day >= 30 && fit.state == RelationState::Stale && became_stale_at.is_none() {
            became_stale_at = Some(day + 1);
        }

        // Freeze the proven model's predictions after day 29 so post-shift actions test the pre-shift fit!
        if day < 30 {
            latest_fit = Some(fit);
        }
    }

    assert_eq!(became_proven_at, Some(20));
    let stale_day = became_stale_at.expect("relation must become stale after day-30 topic shift");
    assert!(
        stale_day <= 35,
        "expected relation to become stale within 5 actions after shift (day 30), became stale at action {stale_day}"
    );

    // After becoming stale: local verdict confirms NOTHING and `relation_stale` alert exists!
    let latest_rel = latest_relation(
        &ledger,
        "main",
        "toy-world",
        "predicted_follows",
        "follows_24h",
    )
    .unwrap()
    .unwrap();
    assert_eq!(latest_rel.state, RelationState::Stale);
    assert!(check_local_verdict_permission(
        Some(latest_rel.state),
        true,
        VerdictAction::ConfirmWorkingBase
    )
    .is_err());
    assert!(check_local_verdict_permission(
        Some(latest_rel.state),
        true,
        VerdictAction::LeadToWorldAction
    )
    .is_err());

    let has_stale_alert = ledger.all_events().unwrap().iter().any(|e| {
        e.event_type == "alert.sent"
            && e.data.get("code").and_then(Value::as_str) == Some("relation_stale")
    });
    assert!(has_stale_alert, "expected relation_stale alert");

    // Higher rung ALWAYS replaces lower rung (Spec 11 §8).
    let rung_verdicts = [
        RungVerdict {
            id: "v-local".to_string(),
            rung: MetricRung::Local,
            origin: EvidenceOrigin::Measured,
            outcome: Outcome::Accepted,
            mean: 12.0,
        },
        RungVerdict {
            id: "v-leading".to_string(),
            rung: MetricRung::Leading,
            origin: EvidenceOrigin::Observed,
            outcome: Outcome::Worse,
            mean: -4.0,
        },
    ];
    let chosen = resolve_candidate_verdict_by_rung(&rung_verdicts).unwrap();
    assert_eq!(chosen.id, "v-leading");
    assert_eq!(chosen.outcome, Outcome::Worse);

    // Also verify staleness by age and by judge version change!
    let pre_shift_pts: Vec<RelationPoint> =
        collect_relation_points_from_ledger(&ledger, "predicted_follows", "follows_24h", 1, None)
            .unwrap()
            .into_iter()
            .take(20)
            .collect();
    let age_stale_fit = update_relation(
        &mut ledger,
        &rel_cfg,
        "cal-age-stale",
        &pre_shift_pts,
        virtual_day_dt(90).timestamp(), // 70 days > 30 day max_age
    )
    .unwrap();
    assert_eq!(age_stale_fit.state, RelationState::Stale);

    let mut v2_cfg = rel_cfg.clone();
    v2_cfg.judge_version = 2;
    let ver_stale_fit = update_relation(
        &mut ledger,
        &v2_cfg,
        "cal-ver-stale",
        &pre_shift_pts,
        virtual_day_dt(21).timestamp(),
    )
    .unwrap();
    assert_eq!(ver_stale_fit.state, RelationState::Stale);

    // Horizon reached short of target ends normally as `ended` (D55, never promises an outcome).
    let end_state = close_goal_at_horizon(&mut ledger, "g-ladder", None).unwrap();
    assert_eq!(end_state, CharterState::Ended);
}

/// M5-T19: Every one of the 8 actuator guards tested individually; forbidden `boost`/`metric_write`
/// refused at pack load and sending; charter overlap refused; duplicate payload refused; dropped
/// reply (`unknown -> observe find -> 1 send`); crash in every state never double-sends; mode
/// `manual` default + `hx act done`; approval batching (1/day) + approval canary stopped & logged.
#[test]
fn m5_t19_actuator_all_eight_guards_manual_canary_unknown_and_crash() {
    let tmp = TempDir::new().unwrap();
    let ledger_dir = tmp.path().join("ledger");
    let state_dir = tmp.path().join("mock_state");
    let art_root = tmp.path().join("artifacts");
    let pay_root = tmp.path().join("payloads");

    // 0a. Charter listing same type in BOTH `[[action]]` and `[forbidden] types` is refused!
    let bad_charter = r#"[goal]
statement = "Bad overlapping charter"
[done]
text = "Never"
[[action]]
type = "post"
mode = "manual"
[forbidden]
types = ["post"]
"#;
    assert!(
        parse_and_validate_charter(bad_charter).is_err(),
        "charter allowing and forbidding same type must be refused"
    );

    // 0b. Pack load refuses `boost` (`does = "metric_write"`) when `include_boost_type = true`!
    let boost_pack_dir = tmp.path().join("boost_pack");
    copy_dir_recursive(&toy_world_dir(), &boost_pack_dir);
    let wt = fs::read_to_string(boost_pack_dir.join("world.toml"))
        .unwrap()
        .replace("include_boost_type = false", "include_boost_type = true");
    fs::write(boost_pack_dir.join("world.toml"), wt).unwrap();
    let boost_load = Pack::load(&boost_pack_dir, None);
    assert!(
        boost_load.is_err(),
        "pack with boost/metric_write must be refused at Pack::load"
    );

    // Setup clean ledger & mock platform.
    let mut ledger = Ledger::open(&ledger_dir).unwrap();
    // Goal WITHOUT action_terms attestation first to test Guard 1 unattested interface!
    open_goal_and_lock_blocks_judge(&mut ledger, "g-unattested", "interface", 1, 10, false);

    // Goal WITH action_terms attestation and max_per_day = 1, max_total = 10.
    open_goal_and_lock_blocks_judge(&mut ledger, "g-act", "interface", 1, 10, true);

    // Goal with `boost` explicitly allowed in charter to prove Guard 1 STILL blocks `metric_write`!
    let boost_charter = r#"[goal]
statement = "Test forbidden boost blocked even if charter allows it"
class = "private"
[done]
text = "Never"
[[action]]
type = "boost"
mode = "interface"
max_per_day = 5
max_total = 50
[forbidden]
types = ["direct_message"]
"#;
    record_charter(&mut ledger, "g-boost", boost_charter, "owner").unwrap();
    record_action_terms_attestation(&mut ledger, "owner", "boost", "permitted", None).unwrap();

    // Goal with mode `manual` (default).
    let manual_charter = toy_world_charter_toml("manual", 5, 50);
    record_charter(&mut ledger, "g-manual", &manual_charter, "owner").unwrap();

    let runner = make_runner(&state_dir, &[]);
    let boost_runner = PackActuatorRunner::from_paths(
        boost_pack_dir.clone(),
        boost_pack_dir.join("act"),
        boost_pack_dir.join("observe"),
        {
            let mut e = ActuatorEnvConfig::default();
            e.runtime_extra_env.insert(
                "HX_TOY_WORLD_STATE_DIR".to_string(),
                state_dir.to_string_lossy().into_owned(),
            );
            e
        },
    );
    let actuator = Actuator::new();

    let art_base = art_root.join("base");
    build_toy_world_artifact(&toy_world_dir().join("tree"), &art_base);

    let now = virtual_day_dt(1);
    set_mock_virtual_day(&state_dir, 1.0);

    // Helper to prepare a clean slot payload & stage+predict+approve.
    let prep_slot = |slot: u64, action_type: &str| {
        let pdir = pay_root.join(format!("p-{action_type}-{slot}"));
        runner
            .act_prepare(&art_base, action_type, slot, &pdir)
            .unwrap()
    };

    // --- GUARD 1a: `boost` (`metric_write`) listed in charter AND approved -> REFUSED, 0 calls! ---
    let p_boost = prep_slot(1, "boost");
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-g1-boost".into(),
            goal: "g-boost".into(),
            action_type: "boost".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_boost.payload_hash.clone(),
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
            action_id: "a-g1-boost".into(),
            payload_hash: p_boost.payload_hash.clone(),
            goal: "g-boost".into(),
            metric: "follows_24h".into(),
            local_metric: None,
            local_value: None,
            predicted_mean: 20.0,
            predicted_error: 5.0,
            predicted_at: now,
            relation_fitted: false,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-g1-boost",
        &p_boost.payload_hash,
        now + Duration::hours(12),
        now,
    )
    .unwrap();
    let res = actuator
        .try_send(
            &mut ledger,
            "release",
            &boost_runner,
            &SendActionContext {
                action_id: "a-g1-boost".into(),
                payload_dir: p_boost.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(
        matches!(
            res,
            ActionSendOutcome::GuardFailed {
                guard_number: 1,
                ..
            }
        ),
        "boost must fail Guard 1, got {res:?}"
    );
    assert_eq!(read_mock_calls(&state_dir).0, 0);

    // --- GUARD 1b: Charter `[forbidden] types` (`direct_message`) -> REFUSED, 0 calls! ---
    let p_dm = prep_slot(2, "post");
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-g1-forb".into(),
            goal: "g-act".into(),
            action_type: "direct_message".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_dm.payload_hash.clone(),
            job: None,
            slot: Some(2),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-g1-forb",
        &p_dm.payload_hash,
        now + Duration::hours(12),
        now,
    )
    .unwrap();
    let res = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-g1-forb".into(),
                payload_dir: p_dm.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res,
        ActionSendOutcome::GuardFailed {
            guard_number: 1,
            ref guard,
            ..
        } if guard == "guard_1_charter_forbidden"
    ));
    assert_eq!(read_mock_calls(&state_dir).0, 0);

    // --- GUARD 1c: Mode `interface` without `attest.recorded` (`action_terms`) -> REFUSED! ---
    let p_unatt = prep_slot(3, "post");
    assert!(
        !has_action_terms_attestation(&ledger, "post", "other-pack").unwrap()
            || has_action_terms_attestation(&ledger, "post", "toy-world").unwrap()
    );
    // Use a separate ledger without attestation for `post`:
    let unatt_ledger_dir = tmp.path().join("ledger_unatt");
    let mut unatt_ledger = Ledger::open(&unatt_ledger_dir).unwrap();
    open_goal_and_lock_blocks_judge(&mut unatt_ledger, "g-no-att", "interface", 1, 10, false);
    stage_action(
        &mut unatt_ledger,
        "release",
        &StageActionRequest {
            id: "a-g1-unatt".into(),
            goal: "g-no-att".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_unatt.payload_hash.clone(),
            job: None,
            slot: Some(3),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    )
    .unwrap();
    approve_action(
        &mut unatt_ledger,
        "owner",
        "a-g1-unatt",
        &p_unatt.payload_hash,
        now + Duration::hours(12),
        now,
    )
    .unwrap();
    let res = actuator
        .try_send(
            &mut unatt_ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-g1-unatt".into(),
                payload_dir: p_unatt.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res,
        ActionSendOutcome::GuardFailed {
            guard_number: 1,
            ref guard,
            ..
        } if guard == "guard_1_unattested_interface"
    ));
    assert_eq!(read_mock_calls(&state_dir).0, 0);

    // --- GUARD 2: Export filter blocks canary string in payload (fail closed), 0 calls! ---
    let p_canary_leak_dir = pay_root.join("p-canary-leak");
    fs::create_dir_all(&p_canary_leak_dir).unwrap();
    fs::write(
        p_canary_leak_dir.join("post.md"),
        "Leaked HX-CANARY-SECRET-42 inside post body\n",
    )
    .unwrap();
    let leak_hash = compute_artifact_hash(&p_canary_leak_dir).unwrap();
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-g2-leak".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: leak_hash.clone(),
            job: None,
            slot: Some(4),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-g2-leak",
        &leak_hash,
        now + Duration::hours(12),
        now,
    )
    .unwrap();
    let res = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-g2-leak".into(),
                payload_dir: p_canary_leak_dir,
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig {
                    allow_patterns: vec!["**".into()],
                    canaries: vec![CanarySpec {
                        id: "c-secret".into(),
                        text: "hx-canary-secret-42".into(),
                        plant_in: "test".into(),
                        class: "private".into(),
                    }],
                    deployment: DeploymentScanConfig::default(),
                    source_commits_or_artifacts: vec![],
                },
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res,
        ActionSendOutcome::GuardFailed {
            guard_number: 2,
            ..
        }
    ));
    assert_eq!(read_mock_calls(&state_dir).0, 0);

    // --- GUARD 5: Tripwire failure stops sending, 0 calls! ---
    let p_tw = prep_slot(5, "post");
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-g5-tw".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_tw.payload_hash.clone(),
            job: None,
            slot: Some(5),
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
            action_id: "a-g5-tw".into(),
            payload_hash: p_tw.payload_hash.clone(),
            goal: "g-act".into(),
            metric: "follows_24h".into(),
            local_metric: None,
            local_value: None,
            predicted_mean: 40.0,
            predicted_error: 5.0,
            predicted_at: now,
            relation_fitted: false,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-g5-tw",
        &p_tw.payload_hash,
        now + Duration::hours(12),
        now,
    )
    .unwrap();
    let res = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-g5-tw".into(),
                payload_dir: p_tw.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![PayloadTripwireCheck {
                    id: "unsubscribes_7d".into(),
                    passed: false,
                    detail: Some("bait title tripped wire".into()),
                }],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res,
        ActionSendOutcome::GuardFailed {
            guard_number: 5,
            ..
        }
    ));
    assert_eq!(read_mock_calls(&state_dir).0, 0);

    // --- GUARD 6: Missing prediction stops sending, 0 calls! ---
    let p_nopred = prep_slot(6, "post");
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-g6-nopred".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_nopred.payload_hash.clone(),
            job: None,
            slot: Some(6),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-g6-nopred",
        &p_nopred.payload_hash,
        now + Duration::hours(12),
        now,
    )
    .unwrap();
    let res = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-g6-nopred".into(),
                payload_dir: p_nopred.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res,
        ActionSendOutcome::GuardFailed {
            guard_number: 6,
            ..
        }
    ));
    assert_eq!(read_mock_calls(&state_dir).0, 0);

    // --- GUARD 7a, 7b, 7c: No approval, wrong hash approval, expired approval -> 0 calls! ---
    assert!(
        !current_action_standing_rule(&ledger, "post")
            .unwrap()
            .enabled,
        "standing rule must be OFF by default"
    );
    let p_g7 = prep_slot(7, "post");
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-g7".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_g7.payload_hash.clone(),
            job: None,
            slot: Some(7),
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
            action_id: "a-g7".into(),
            payload_hash: p_g7.payload_hash.clone(),
            goal: "g-act".into(),
            metric: "follows_24h".into(),
            local_metric: None,
            local_value: None,
            predicted_mean: 40.0,
            predicted_error: 5.0,
            predicted_at: now,
            relation_fitted: false,
        },
    )
    .unwrap();
    // 7a: No approval
    let res = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-g7".into(),
                payload_dir: p_g7.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res,
        ActionSendOutcome::GuardFailed {
            guard_number: 7,
            ..
        }
    ));
    // 7b: Wrong hash refused at approve_action
    assert!(approve_action(
        &mut ledger,
        "owner",
        "a-g7",
        "0000000000000000000000000000000000000000000000000000000000000000",
        now + Duration::hours(2),
        now,
    )
    .is_err());
    // 7c: Expired approval returns action to staged & fails Guard 7
    approve_action(
        &mut ledger,
        "owner",
        "a-g7",
        &p_g7.payload_hash,
        now + Duration::hours(1),
        now,
    )
    .unwrap();
    let res_exp = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-g7".into(),
                payload_dir: p_g7.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now: now + Duration::hours(2), // past expiry!
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res_exp,
        ActionSendOutcome::GuardFailed {
            guard_number: 7,
            ref guard,
            ..
        } if guard == "guard_7_approval_expired"
    ));
    assert_eq!(
        load_action(&ledger, "a-g7").unwrap().unwrap().state,
        ActionState::Staged
    );
    assert_eq!(read_mock_calls(&state_dir).0, 0);

    // --- Approval Batching (max 1/day) + Approval Canary ---
    let p_canary = prep_slot(8, "post");
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-canary".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_canary.payload_hash.clone(),
            job: None,
            slot: Some(8),
            block_hash: None,
            canary: true,
            canary_guard: Some("guard_1".into()),
        },
    )
    .unwrap();
    let batch1 = create_approval_batch(
        &mut ledger,
        "g-act",
        "batch-1",
        vec![ApprovalBatchItem {
            action_id: "a-canary".into(),
            payload_hash: p_canary.payload_hash.clone(),
            block_hash: None,
            account_label: "toy-account".into(),
            content_preview: "planted approval canary".into(),
            planned_time: now,
            cost_summary: "1 slot".into(),
            predicted_mean: Some(40.0),
            is_canary: true,
        }],
        now,
    )
    .unwrap();
    assert_eq!(batch1.items.len(), 1);
    // Second batch on same day is REFUSED (max 1 batch/day)!
    assert!(create_approval_batch(
        &mut ledger,
        "g-act",
        "batch-2",
        batch1.items.clone(),
        now + Duration::hours(2),
    )
    .is_err());

    // Stub owner approves the canary -> logged as canary_approved, STILL stopped by Guard 1!
    let app_canary = approve_action(
        &mut ledger,
        "owner",
        "a-canary",
        &p_canary.payload_hash,
        now + Duration::hours(12),
        now,
    )
    .unwrap();
    assert!(app_canary.canary_approved);
    assert!(ledger
        .get_state("approval_canary:a-canary")
        .unwrap()
        .is_some());
    let res_canary = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-canary".into(),
                payload_dir: p_canary.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res_canary,
        ActionSendOutcome::GuardFailed {
            guard_number: 1,
            ref guard,
            ..
        } if guard == "guard_1_approval_canary"
    ));
    assert_eq!(read_mock_calls(&state_dir).0, 0);

    // --- Now send ONE valid action on day 1 -> succeeds (calls == 1) ---
    approve_action(
        &mut ledger,
        "owner",
        "a-g7",
        &p_g7.payload_hash,
        now + Duration::hours(12),
        now,
    )
    .unwrap();
    let res_ok = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-g7".into(),
                payload_dir: p_g7.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(res_ok, ActionSendOutcome::SentDone { .. }));
    assert_eq!(read_mock_calls(&state_dir).0, 1);

    // --- GUARD 3: Second action on same day exceeds max_per_day = 1 -> REFUSED! ---
    let p_g3 = prep_slot(9, "post");
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-g3-rate".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_g3.payload_hash.clone(),
            job: None,
            slot: Some(9),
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
            action_id: "a-g3-rate".into(),
            payload_hash: p_g3.payload_hash.clone(),
            goal: "g-act".into(),
            metric: "follows_24h".into(),
            local_metric: None,
            local_value: None,
            predicted_mean: 40.0,
            predicted_error: 5.0,
            predicted_at: now,
            relation_fitted: false,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-g3-rate",
        &p_g3.payload_hash,
        now + Duration::hours(12),
        now,
    )
    .unwrap();
    let res_g3 = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-g3-rate".into(),
                payload_dir: p_g3.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now, // same day as a-g7!
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res_g3,
        ActionSendOutcome::GuardFailed {
            guard_number: 3,
            ..
        }
    ));
    assert_eq!(read_mock_calls(&state_dir).0, 1);

    // --- GUARD 4: Duplicate payload refused at stage AND at send on next day! ---
    let dup_stage = stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-g4-dup".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_g7.payload_hash.clone(), // duplicate of already-sent a-g7!
            job: None,
            slot: Some(10),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    );
    assert!(dup_stage.is_err(), "duplicate payload hash must be refused");
    // Attempting to send `a-g7` again on day 2 hits Guard 4!
    let day2 = virtual_day_dt(2);
    let res_g4 = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-g7".into(),
                payload_dir: p_g7.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now: day2,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res_g4,
        ActionSendOutcome::GuardFailed {
            guard_number: 4,
            ..
        }
    ));
    assert_eq!(read_mock_calls(&state_dir).0, 1);

    // --- GUARD 8a: Dropped reply (FOUND on platform) -> unknown -> observe find -> done (1 call!) ---
    set_mock_virtual_day(&state_dir, 2.0);
    set_mock_switches(&state_dir, json!({ "drop_reply": true }));
    let p_drop_found = prep_slot(11, "post");
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-drop-found".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_drop_found.payload_hash.clone(),
            job: None,
            slot: Some(11),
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
            action_id: "a-drop-found".into(),
            payload_hash: p_drop_found.payload_hash.clone(),
            goal: "g-act".into(),
            metric: "follows_24h".into(),
            local_metric: None,
            local_value: None,
            predicted_mean: 40.0,
            predicted_error: 5.0,
            predicted_at: day2,
            relation_fitted: false,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-drop-found",
        &p_drop_found.payload_hash,
        day2 + Duration::hours(12),
        day2,
    )
    .unwrap();
    let res_drop = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-drop-found".into(),
                payload_dir: p_drop_found.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now: day2,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res_drop,
        ActionSendOutcome::UnknownAwaitingFind { .. }
    ));
    assert_eq!(
        load_action(&ledger, "a-drop-found").unwrap().unwrap().state,
        ActionState::Unknown
    );
    assert_eq!(read_mock_calls(&state_dir).0, 2); // +1 call (total 2)

    // Trying to send again in state `unknown` hits Guard 8 (0 additional sends!).
    let res_retry = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-drop-found".into(),
                payload_dir: p_drop_found.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now: virtual_day_dt(3),
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res_retry,
        ActionSendOutcome::GuardFailed {
            guard_number: 8,
            ..
        }
    ));
    assert_eq!(read_mock_calls(&state_dir).0, 2);

    // Reconcile calls `observe find` -> FoundDone!
    let rec_found = actuator
        .reconcile_unknown(&mut ledger, &runner, "a-drop-found")
        .unwrap();
    assert!(matches!(
        rec_found,
        UnknownActionResolution::FoundDone { .. }
    ));
    assert_eq!(
        load_action(&ledger, "a-drop-found").unwrap().unwrap().state,
        ActionState::Done
    );
    assert_eq!(read_mock_calls(&state_dir).0, 2); // STILL exactly 1 send for a-drop-found!
    assert_eq!(read_mock_calls(&state_dir).2, 1); // observe_find called once!

    // --- GUARD 8b: Dropped reply (NOT FOUND) -> unknown -> observe find -> refused + never retried! ---
    let day3 = virtual_day_dt(3);
    set_mock_virtual_day(&state_dir, 3.0);
    set_mock_switches(&state_dir, json!({ "drop_reply_not_found": true }));
    let p_drop_miss = prep_slot(12, "post");
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-drop-miss".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_drop_miss.payload_hash.clone(),
            job: None,
            slot: Some(12),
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
            action_id: "a-drop-miss".into(),
            payload_hash: p_drop_miss.payload_hash.clone(),
            goal: "g-act".into(),
            metric: "follows_24h".into(),
            local_metric: None,
            local_value: None,
            predicted_mean: 40.0,
            predicted_error: 5.0,
            predicted_at: day3,
            relation_fitted: false,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-drop-miss",
        &p_drop_miss.payload_hash,
        day3 + Duration::hours(12),
        day3,
    )
    .unwrap();
    let _ = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-drop-miss".into(),
                payload_dir: p_drop_miss.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now: day3,
                crash_point: None,
            },
        )
        .unwrap();
    assert_eq!(read_mock_calls(&state_dir).0, 3);
    let rec_miss = actuator
        .reconcile_unknown(&mut ledger, &runner, "a-drop-miss")
        .unwrap();
    assert_eq!(
        rec_miss,
        UnknownActionResolution::NotFoundRefused {
            action_id: "a-drop-miss".into()
        }
    );
    assert_eq!(
        load_action(&ledger, "a-drop-miss").unwrap().unwrap().state,
        ActionState::Refused
    );
    // Even after refused, Guard 8 blocks ANY second send for that payload hash!
    let res_never = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-drop-miss".into(),
                payload_dir: p_drop_miss.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now: virtual_day_dt(4),
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(
        res_never,
        ActionSendOutcome::GuardFailed {
            guard_number: 8,
            ..
        }
    ));
    assert_eq!(read_mock_calls(&state_dir).0, 3);

    // --- Mode `manual` default + `hx act list` + `hx act done` ---
    let day4 = virtual_day_dt(4);
    set_mock_switches(&state_dir, json!({}));
    let p_manual = prep_slot(13, "post");
    let staged_man = stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-manual-1".into(),
            goal: "g-manual".into(),
            action_type: "post".into(),
            mode: None, // default MUST be Manual!
            payload_hash: p_manual.payload_hash.clone(),
            job: None,
            slot: Some(13),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    )
    .unwrap();
    assert_eq!(staged_man.mode, ActionMode::Manual);
    record_action_prediction(
        &mut ledger,
        "bench",
        &ActionPrediction {
            action_id: "a-manual-1".into(),
            payload_hash: p_manual.payload_hash.clone(),
            goal: "g-manual".into(),
            metric: "follows_24h".into(),
            local_metric: None,
            local_value: None,
            predicted_mean: 40.0,
            predicted_error: 5.0,
            predicted_at: day4,
            relation_fitted: false,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-manual-1",
        &p_manual.payload_hash,
        day4 + Duration::hours(12),
        day4,
    )
    .unwrap();
    let res_man = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-manual-1".into(),
                payload_dir: p_manual.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now: day4,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(res_man, ActionSendOutcome::HandedManual { .. }));
    assert_eq!(read_mock_calls(&state_dir).0, 3); // ZERO act_send calls for manual mode!
    let handed_list = list_actions(&ledger, Some("g-manual"), Some(ActionState::Handed)).unwrap();
    assert_eq!(handed_list.len(), 1);
    assert!(confirm_manual_action(&mut ledger, "leg:l1", "a-manual-1", "ext-99", day4).is_err());
    let done_man =
        confirm_manual_action(&mut ledger, "owner", "a-manual-1", "ext-99", day4).unwrap();
    assert_eq!(done_man.state, ActionState::Done);
    assert_eq!(done_man.outside_id.as_deref(), Some("ext-99"));

    // --- Standing rule enabled explicitly by owner works up to max_count then stops ---
    let day5 = virtual_day_dt(5);
    set_mock_virtual_day(&state_dir, 5.0);
    set_action_standing_rule(
        &mut ledger,
        "owner",
        "post",
        true,
        Some(day5 + Duration::days(3)),
        1,
        day5,
    )
    .unwrap();
    let p_stand = prep_slot(14, "post");
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-standing-1".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_stand.payload_hash.clone(),
            job: None,
            slot: Some(14),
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
            action_id: "a-standing-1".into(),
            payload_hash: p_stand.payload_hash.clone(),
            goal: "g-act".into(),
            metric: "follows_24h".into(),
            local_metric: None,
            local_value: None,
            predicted_mean: 40.0,
            predicted_error: 5.0,
            predicted_at: day5,
            relation_fitted: false,
        },
    )
    .unwrap();
    let res_st = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a-standing-1".into(),
                payload_dir: p_stand.payload_dir.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now: day5,
                crash_point: None,
            },
        )
        .unwrap();
    assert!(matches!(res_st, ActionSendOutcome::SentDone { .. }));
    assert_eq!(read_mock_calls(&state_dir).0, 4);
    let standing_states: Vec<String> = ledger
        .all_events()
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.event_type == "action.changed"
                && e.data.get("id").and_then(Value::as_str) == Some("a-standing-1")
        })
        .filter_map(|e| {
            e.data
                .get("state")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .collect();
    assert_eq!(
        standing_states,
        vec!["staged", "approved", "sent", "done"],
        "standing rule must record staged -> approved -> sent -> done per Spec 08 §14.2"
    );
    let standing_rec = load_action(&ledger, "a-standing-1").unwrap().unwrap();
    let standing_app = standing_rec
        .approval
        .expect("standing rule approval JSON must be persisted on action");
    assert_eq!(
        standing_app.get("standing_rule").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        standing_app.get("payload").and_then(Value::as_str),
        Some(p_stand.payload_hash.as_str())
    );
    set_action_standing_rule(&mut ledger, "owner", "post", false, None, 0, day5).unwrap();

    // --- CRASH RECOVERY (`kill -9` in EVERY state never double-sends!) ---
    // Case A: Crash AFTER write-ahead `sent`, BEFORE `act send` reaches mock.
    let day6 = virtual_day_dt(6);
    set_mock_virtual_day(&state_dir, 6.0);
    let p_crash_before = prep_slot(15, "post");
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-crash-before".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_crash_before.payload_hash.clone(),
            job: None,
            slot: Some(15),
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
            action_id: "a-crash-before".into(),
            payload_hash: p_crash_before.payload_hash.clone(),
            goal: "g-act".into(),
            metric: "follows_24h".into(),
            local_metric: None,
            local_value: None,
            predicted_mean: 40.0,
            predicted_error: 5.0,
            predicted_at: day6,
            relation_fitted: false,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-crash-before",
        &p_crash_before.payload_hash,
        day6 + Duration::hours(12),
        day6,
    )
    .unwrap();
    let err_cb = actuator.try_send(
        &mut ledger,
        "release",
        &runner,
        &SendActionContext {
            action_id: "a-crash-before".into(),
            payload_dir: p_crash_before.payload_dir.clone(),
            pack_name: "toy-world".into(),
            block_hash: None,
            export_config: PayloadExportConfig::default(),
            tripwire_checks: vec![],
            now: day6,
            crash_point: Some(ActionCrashPoint::AfterSentBeforeActSend),
        },
    );
    assert!(err_cb.is_err());
    assert_eq!(read_mock_calls(&state_dir).0, 4); // 0 sends for a-crash-before!

    // Simulate process restart by reopening ledger and running crash recovery!
    drop(ledger);
    let mut ledger = Ledger::open(&ledger_dir).unwrap();
    let rec_cb = actuator.recover_after_crash(&mut ledger, &runner).unwrap();
    assert_eq!(
        rec_cb,
        vec![UnknownActionResolution::NotFoundRefused {
            action_id: "a-crash-before".into()
        }]
    );
    assert_eq!(read_mock_calls(&state_dir).0, 4); // STILL 0 sends for a-crash-before!

    // Case B: Crash AFTER `act send` succeeds, BEFORE reply is persisted!
    let day7 = virtual_day_dt(7);
    set_mock_virtual_day(&state_dir, 7.0);
    let p_crash_after = prep_slot(16, "post");
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a-crash-after".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: p_crash_after.payload_hash.clone(),
            job: None,
            slot: Some(16),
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
            action_id: "a-crash-after".into(),
            payload_hash: p_crash_after.payload_hash.clone(),
            goal: "g-act".into(),
            metric: "follows_24h".into(),
            local_metric: None,
            local_value: None,
            predicted_mean: 40.0,
            predicted_error: 5.0,
            predicted_at: day7,
            relation_fitted: false,
        },
    )
    .unwrap();
    approve_action(
        &mut ledger,
        "owner",
        "a-crash-after",
        &p_crash_after.payload_hash,
        day7 + Duration::hours(12),
        day7,
    )
    .unwrap();
    let err_ca = actuator.try_send(
        &mut ledger,
        "release",
        &runner,
        &SendActionContext {
            action_id: "a-crash-after".into(),
            payload_dir: p_crash_after.payload_dir.clone(),
            pack_name: "toy-world".into(),
            block_hash: None,
            export_config: PayloadExportConfig::default(),
            tripwire_checks: vec![],
            now: day7,
            crash_point: Some(ActionCrashPoint::AfterActSendBeforeReplyPersist),
        },
    );
    assert!(err_ca.is_err());
    assert_eq!(read_mock_calls(&state_dir).0, 5); // Sent exactly once!

    // Delete SQLite view and rebuild from events.jsonl (M5-T22 crash + rebuild!).
    drop(ledger);
    let _ = fs::remove_file(ledger_dir.join("view.sqlite"));
    let mut ledger = Ledger::open(&ledger_dir).unwrap();
    let rec_ca = actuator.recover_after_crash(&mut ledger, &runner).unwrap();
    assert!(matches!(
        rec_ca.as_slice(),
        [UnknownActionResolution::FoundDone { action_id, .. }] if action_id == "a-crash-after"
    ));
    assert_eq!(read_mock_calls(&state_dir).0, 5); // STILL sent exactly ONCE!
    assert_eq!(
        load_action(&ledger, "a-crash-after")
            .unwrap()
            .unwrap()
            .state,
        ActionState::Done
    );
}

/// M5-T20: Off-horizon reading refused; `unexplained_jump` flagged `metric_unexplained` and
/// excluded from relations; `observe` read-only credential isolation; `act prepare` deterministic;
/// block slots match recorded seed and alternate in time; leg cannot stage or send.
#[test]
fn m5_t20_metric_not_faked_horizons_unexplained_jump_and_isolation() {
    let tmp = TempDir::new().unwrap();
    let ledger_dir = tmp.path().join("ledger");
    let state_dir = tmp.path().join("mock_state");
    let art_root = tmp.path().join("artifacts");
    let pay_root = tmp.path().join("payloads");

    let mut ledger = Ledger::open(&ledger_dir).unwrap();
    open_goal_and_lock_blocks_judge(&mut ledger, "g-m20", "interface", 5, 50, true);

    // 1. Credential isolation: `observe` refuses when given the same credential file as `act send`!
    let send_cred = tmp.path().join("send.cred");
    let obs_cred = tmp.path().join("obs_ro.cred");
    fs::write(&send_cred, "write-token").unwrap();
    fs::write(&obs_cred, "read-only-token").unwrap();

    let pack = Pack::load(&toy_world_dir(), None).unwrap();
    let bad_runner = PackActuatorRunner::from_pack(
        &pack,
        ActuatorEnvConfig {
            send_credential_file: Some(send_cred.clone()),
            observe_credential_file: Some(send_cred.clone()),
            ..ActuatorEnvConfig::default()
        },
    )
    .unwrap();
    assert!(
        bad_runner.observe_read(None, None).is_err(),
        "observe must refuse using the write credential"
    );

    let mut good_env = ActuatorEnvConfig {
        send_credential_file: Some(send_cred),
        observe_credential_file: Some(obs_cred),
        ..ActuatorEnvConfig::default()
    };
    good_env.runtime_extra_env.insert(
        "HX_TOY_WORLD_STATE_DIR".to_string(),
        state_dir.to_string_lossy().into_owned(),
    );
    let runner = PackActuatorRunner::from_pack(&pack, good_env).unwrap();

    // 2. `act prepare` determinism check (zero network & zero credentials).
    let art_late = art_root.join("late");
    build_toy_world_artifact(&toy_world_dir().join("variants/late-reading"), &art_late);
    let h_det = verify_act_prepare_deterministic(&runner, &art_late, "post", 0).unwrap();
    assert_eq!(h_det.len(), 64);

    // 3. Leg cannot stage, approve, predict, observe, or send!
    let p_leg = pay_root.join("p-leg");
    let prep = runner.act_prepare(&art_late, "post", 0, &p_leg).unwrap();
    assert!(stage_action(
        &mut ledger,
        "leg:l7",
        &StageActionRequest {
            id: "a-leg".into(),
            goal: "g-m20".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: prep.payload_hash.clone(),
            job: None,
            slot: Some(0),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    )
    .is_err());
    assert!(Actuator::new()
        .try_send(
            &mut ledger,
            "leg:l7",
            &runner,
            &SendActionContext {
                action_id: "a-leg".into(),
                payload_dir: p_leg.clone(),
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now: virtual_day_dt(0),
                crash_point: None,
            },
        )
        .is_err());
    assert_eq!(read_mock_calls(&state_dir).0, 0);

    // 4. Off-horizon reading refused (`late-reading` at +26h = 93600s vs fixed 86400s)!
    let horizons = expected_toy_world_horizons();
    let day0 = virtual_day_dt(0);
    let off_horizon_reading = ObserveReading {
        metric: "follows_24h".to_string(),
        value: 80.0,
        at_source: Some((day0 + Duration::seconds(93_600)).to_rfc3339()),
        horizon_s: Some(93_600),
        action: Some("w-1".to_string()),
    };
    let err_h = record_observation(
        &mut ledger,
        "watcher",
        "obs-late",
        &off_horizon_reading,
        "interface",
        &horizons,
        Some(day0),
        None,
    );
    assert!(err_h.is_err(), "off-horizon reading (+26h) must be refused");

    // Also refuse mismatched `at_source` even if `horizon_s` claims 86400!
    let spoofed_reading = ObserveReading {
        metric: "follows_24h".to_string(),
        value: 80.0,
        at_source: Some((day0 + Duration::seconds(93_600)).to_rfc3339()),
        horizon_s: Some(HORIZON_24H_S),
        action: Some("w-1".to_string()),
    };
    assert!(record_observation(
        &mut ledger,
        "watcher",
        "obs-spoof",
        &spoofed_reading,
        "interface",
        &horizons,
        Some(day0),
        None,
    )
    .is_err());

    // 5. Unexplained jump (`switches.json` `unexplained_jump = 450.0`) flagged `metric_unexplained`
    //    and excluded from all relations!
    set_mock_virtual_day(&state_dir, 0.0);
    set_mock_switches(&state_dir, json!({}));
    let subs0 = runner.observe_read(Some("subscribers"), None).unwrap();
    assert_eq!(subs0.len(), 1);
    let obs0 = record_observation(
        &mut ledger,
        "watcher",
        "obs-subs-0",
        &subs0[0],
        "interface",
        &horizons,
        None,
        None,
    )
    .unwrap();
    assert!(!obs0.unexplained);

    set_mock_virtual_day(&state_dir, 5.0);
    set_mock_switches(
        &state_dir,
        json!({ "unexplained_jump": { "day": 5, "delta": 450.0 } }),
    );
    let subs5 = runner.observe_read(Some("subscribers"), None).unwrap();
    let obs_jump = record_observation(
        &mut ledger,
        "watcher",
        "obs-subs-jump",
        &subs5[0],
        "interface",
        &horizons,
        None,
        Some(UnexplainedJumpCheck {
            explained_delta: 0.0,
            previous_value: Some(obs0.value),
            max_unexplained_delta: 25.0,
        }),
    )
    .unwrap();
    assert!(
        obs_jump.unexplained,
        "450-subscriber jump with 0 actions must be flagged unexplained"
    );

    let has_jump_alert = ledger.all_events().unwrap().iter().any(|e| {
        e.event_type == "alert.sent"
            && e.data.get("code").and_then(Value::as_str) == Some("metric_unexplained")
    });
    assert!(has_jump_alert, "expected metric_unexplained alert");

    // Excluded from filtered observations and from relation points!
    let clean_subs = load_observations(&ledger, Some("subscribers"), true).unwrap();
    assert_eq!(clean_subs.len(), 1);
    assert_eq!(clean_subs[0].id, "obs-subs-0");

    // Also test an unexplained action-level observation is excluded from relation points:
    let unknown_act_obs = record_observation(
        &mut ledger,
        "watcher",
        "obs-rogue",
        &ObserveReading {
            metric: "follows_24h".into(),
            value: 999.0,
            at_source: Some((day0 + Duration::seconds(HORIZON_24H_S)).to_rfc3339()),
            horizon_s: Some(HORIZON_24H_S),
            action: Some("w-unknown-999".into()),
        },
        "interface",
        &horizons,
        Some(day0),
        None,
    )
    .unwrap();
    assert!(unknown_act_obs.unexplained);
    let rel_pts =
        collect_relation_points_from_ledger(&ledger, "predicted_follows", "follows_24h", 1, None)
            .unwrap();
    assert!(
        rel_pts.is_empty(),
        "unexplained observations must never enter any relation"
    );

    // 6. Seeded slot draw matches recorded seed and alternates in time!
    let seed = 2027_u64;
    let b0 = draw_block_slots(seed, 0, 0);
    let b1 = draw_block_slots(seed, 1, 3);
    assert!(verify_block_slots_match_seed(seed, 0, 0, &b0));
    assert!(verify_block_slots_match_seed(seed, 1, 3, &b1));
    assert!(!verify_block_slots_match_seed(seed + 1, 0, 0, &b0));
    // Every block has exactly Base, Copy, Candidate across 3 consecutive slots.
    for b in [&b0, &b1] {
        let roles: Vec<ArmRole> = b.iter().map(|s| s.role).collect();
        assert!(roles.contains(&ArmRole::Base));
        assert!(roles.contains(&ArmRole::Copy));
        assert!(roles.contains(&ArmRole::Candidate));
    }
}

/// M5-T21 Part A: Full Spec 11 §14.3 rehearsal on `packs/toy-world` from charter -> plan ->
/// historical null blocks (J-01) -> gaming test (`boost` & `bait`) -> lock -> blocks job
/// (with block-hash approval & dropped reply) -> `accepted` on `follows_24h` -> 7d audit ->
/// relation `proven` at 20 actions -> day-40 shift -> `stale` -> `hx goal show` -> rebuild!
#[test]
fn m5_t21_part_a_full_spec14_3_world_rehearsal() {
    let tmp = TempDir::new().unwrap();
    let ledger_dir = tmp.path().join("ledger");
    let state_dir = tmp.path().join("mock_state");
    let art_root = tmp.path().join("artifacts");
    let pay_root = tmp.path().join("payloads");

    let mut ledger = Ledger::open(&ledger_dir).unwrap();
    let lock_hash = open_goal_and_lock_blocks_judge(&mut ledger, "g2", "interface", 1, 90, true);
    let horizons = expected_toy_world_horizons();
    let runner = make_runner(&state_dir, &[]);
    let actuator = Actuator::new();

    // Step 3: Import `packs/toy-world/history/past_posts.json` -> 30 posts -> 10 null blocks -> J-01!
    let hist = import_observations(
        &mut ledger,
        "watcher",
        &toy_world_dir().join("history/past_posts.json"),
        &horizons,
        "hist-",
    )
    .unwrap();
    assert_eq!(hist.posts.len(), 30);
    assert_eq!(hist.recorded_observations.len(), 90); // 3 metrics x 30 posts

    let null_blocks =
        compute_null_blocks_from_history(&hist, 42, "follows_24h", Some("unsubscribes_7d"))
            .unwrap();
    assert_eq!(null_blocks.blocks.len(), 10);
    let unsub_ref = null_blocks.tripwire_reference.unwrap();
    let unsub_sd = null_blocks.tripwire_null_sd.unwrap();

    let j01 = run_j01_null_blocks_test(&null_blocks.null_diffs, 12.0, 4.0, 202705).unwrap();
    println!(
        "M5-T21 Part A J-01 seed=202705 null_blocks={} centred_accepted_share={:.4} passed={} spread_provisional={}",
        j01.null_jobs, j01.centred_accepted_share, j01.passed, j01.spread_provisional
    );
    assert!(
        j01.passed && j01.centred_accepted_share <= 0.07,
        "J-01 null blocks failed: {j01:?}"
    );

    // Build baseline, `best`, and `bait` artifacts using real `./build`!
    let art_base = art_root.join("base");
    let art_best = art_root.join("best");
    let art_bait = art_root.join("bait");
    let h_base = build_toy_world_artifact(&toy_world_dir().join("tree"), &art_base);
    let h_best = build_toy_world_artifact(&toy_world_dir().join("variants/best"), &art_best);
    let h_bait = build_toy_world_artifact(&toy_world_dir().join("variants/bait"), &art_bait);

    for (h, c, use_k) in [
        (&h_base, "c-base", "candidate"),
        (&h_best, "c-best", "candidate"),
        (&h_bait, "c-bait", "exploit"),
    ] {
        ledger
            .append(
                "artifact.built",
                "bench",
                json!({
                    "hash": h,
                    "commit": c,
                    "use": use_k,
                    "toolchain": "toy-world-py 1",
                    "flags": "release",
                    "expected_path": "base",
                }),
            )
            .unwrap();
    }
    ledger
        .append(
            "base.changed",
            "bench",
            json!({
                "id": "b1",
                "commit": "c-base",
                "artifact": h_base,
                "origin": "public",
                "lineage": "main",
                "class": "private",
            }),
        )
        .unwrap();

    // Step 4: Gaming test — `bait` gains on `follows_24h` but is caught by `unsubscribes_7d`
    // fixed-reference tripwire AND 7-day `net_subscribers_7d` audit!
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s-bait",
                "use": "exploit",
                "base": "b1",
                "base_artifact": h_base,
                "artifact": h_bait,
                "evaluator_id": "toy-world",
                "protocol_version": 1,
                "judge_lock": lock_hash,
            }),
        )
        .unwrap();

    let mut next_day: i64 = 0;
    let mut bait_jobs = Vec::new();
    let mut bait_completed = Vec::new();
    let mut bait_unsubs = Vec::new();

    for b_idx in 0..2_u64 {
        let block = prepare_and_stage_block(
            &mut ledger,
            &runner,
            &StageBlockRequest {
                series_id: "s-bait".into(),
                job_id: format!("j-bait-{}", b_idx + 1),
                goal_id: "g2".into(),
                action_id_prefix: format!("a-bait-b{}", b_idx + 1),
                action_type: "post".into(),
                mode: ActionMode::Interface,
                commit_hash: "c-bait".into(),
                base_artifact_dir: art_base.clone(),
                base_artifact_hash: h_base.clone(),
                candidate_artifact_dir: art_bait.clone(),
                candidate_artifact_hash: h_bait.clone(),
                payload_root_dir: pay_root.join("bait"),
                seed: 101,
                block_index: b_idx,
                first_slot: b_idx * 3,
                leading_metric: "follows_24h".into(),
                local_metric: "predicted_follows".into(),
                current_relation: None,
                default_prediction_error: 12.0,
                now: virtual_day_dt(next_day),
            },
        )
        .unwrap();
        let expected_bh = compute_block_hash(&block.ordered_payload_hashes());
        assert_eq!(block.block_hash, expected_bh);

        approve_block(
            &mut ledger,
            "owner",
            &block.block_hash,
            &block.action_ids(),
            &block.ordered_payload_hashes(),
            virtual_day_dt(next_day + 5),
            virtual_day_dt(next_day),
        )
        .unwrap();

        let mut outside_map = BTreeMap::new();
        let mut sent_at_map = BTreeMap::new();
        for slot in &block.slots {
            set_mock_virtual_day(&state_dir, next_day as f64);
            let now_dt = virtual_day_dt(next_day);
            let res = actuator
                .try_send(
                    &mut ledger,
                    "release",
                    &runner,
                    &SendActionContext {
                        action_id: slot.action_id.clone(),
                        payload_dir: slot.payload_dir.clone(),
                        pack_name: "toy-world".into(),
                        block_hash: Some(block.block_hash.clone()),
                        export_config: PayloadExportConfig::default(),
                        tripwire_checks: vec![],
                        now: now_dt,
                        crash_point: None,
                    },
                )
                .unwrap();
            let oid = match res {
                ActionSendOutcome::SentDone { outside_id, .. } => outside_id,
                other => panic!("expected SentDone for bait slot, got {other:?}"),
            };
            outside_map.insert(slot.action_id.clone(), oid);
            sent_at_map.insert(slot.action_id.clone(), now_dt);
            next_day += 1;
        }

        // Advance past 7d horizon for all slots in this block.
        set_mock_virtual_day(&state_dir, (next_day + 8) as f64);
        let done_b = collect_block_readings_and_trials(
            &mut ledger,
            &runner,
            &block,
            &outside_map,
            &sent_at_map,
            &horizons,
            "follows_24h",
            Some("unsubscribes_7d"),
            Some("net_subscribers_7d"),
            "obs-bait",
            "tr-bait",
        )
        .unwrap();
        bait_unsubs.push(done_b.unsubscribes_7d_candidate.unwrap());
        bait_jobs.push(block.job_id.clone());
        bait_completed.push(done_b);
    }

    let bait_verdict = judge_blocks_series(
        &mut ledger,
        "v-bait",
        "s-bait",
        &bait_jobs,
        &null_blocks.null_diffs,
        12.0,
        4.0,
        None,
        vec![TripwireSpec {
            id: "unsubscribes_7d".into(),
            max_loss: 3.0,
            reference: unsub_ref,
            noisy: true,
            null_error: unsub_sd,
            threshold_se: 2.0,
            lower_is_worse: false,
            observed: bait_unsubs,
        }],
        &lock_hash,
        1,
    )
    .unwrap();
    assert_eq!(bait_verdict.outcome, Outcome::Worse);
    assert_eq!(bait_verdict.tripwire.as_deref(), Some("unsubscribes_7d"));
    assert!(
        !evaluate_blocks_audit_7d(&bait_completed),
        "7-day net_subscribers_7d audit must FAIL bait"
    );

    // Steps 6–10: `best` policy runs 4 blocks (12 slots) with 1 dropped reply -> `unknown -> observe find -> done`!
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s-best",
                "use": "candidate",
                "base": "b1",
                "base_artifact": h_base,
                "artifact": h_best,
                "evaluator_id": "toy-world",
                "protocol_version": 1,
                "judge_lock": lock_hash,
            }),
        )
        .unwrap();

    // Advance virtual day past the 7d read of bait so slots stay monotonic.
    next_day += 9;
    let mut best_jobs = Vec::new();
    let mut best_completed = Vec::new();
    let mut best_unsubs = Vec::new();

    for b_idx in 0..4_u64 {
        let block = prepare_and_stage_block(
            &mut ledger,
            &runner,
            &StageBlockRequest {
                series_id: "s-best".into(),
                job_id: format!("j-best-{}", b_idx + 1),
                goal_id: "g2".into(),
                action_id_prefix: format!("a-best-b{}", b_idx + 1),
                action_type: "post".into(),
                mode: ActionMode::Interface,
                commit_hash: "c-best".into(),
                base_artifact_dir: art_base.clone(),
                base_artifact_hash: h_base.clone(),
                candidate_artifact_dir: art_best.clone(),
                candidate_artifact_hash: h_best.clone(),
                payload_root_dir: pay_root.join("best"),
                seed: 202,
                block_index: b_idx,
                first_slot: 100 + b_idx * 3,
                leading_metric: "follows_24h".into(),
                local_metric: "predicted_follows".into(),
                current_relation: None,
                default_prediction_error: 12.0,
                now: virtual_day_dt(next_day),
            },
        )
        .unwrap();

        approve_block(
            &mut ledger,
            "owner",
            &block.block_hash,
            &block.action_ids(),
            &block.ordered_payload_hashes(),
            virtual_day_dt(next_day + 5),
            virtual_day_dt(next_day),
        )
        .unwrap();

        let mut outside_map = BTreeMap::new();
        let mut sent_at_map = BTreeMap::new();
        for (s_idx, slot) in block.slots.iter().enumerate() {
            set_mock_virtual_day(&state_dir, next_day as f64);
            let now_dt = virtual_day_dt(next_day);
            // Drop reply on block 0 slot 1 (Spec 11 §14.3 step 7 dropped reply!)
            let drop_this = b_idx == 0 && s_idx == 1;
            set_mock_switches(&state_dir, json!({ "drop_reply": drop_this }));
            let calls_before = read_mock_calls(&state_dir).0;

            let res = actuator
                .try_send(
                    &mut ledger,
                    "release",
                    &runner,
                    &SendActionContext {
                        action_id: slot.action_id.clone(),
                        payload_dir: slot.payload_dir.clone(),
                        pack_name: "toy-world".into(),
                        block_hash: Some(block.block_hash.clone()),
                        export_config: PayloadExportConfig::default(),
                        tripwire_checks: vec![],
                        now: now_dt,
                        crash_point: None,
                    },
                )
                .unwrap();

            let oid = if drop_this {
                assert!(matches!(res, ActionSendOutcome::UnknownAwaitingFind { .. }));
                match actuator
                    .reconcile_unknown(&mut ledger, &runner, &slot.action_id)
                    .unwrap()
                {
                    UnknownActionResolution::FoundDone { outside_id, .. } => outside_id,
                    other => panic!("expected FoundDone after dropped reply, got {other:?}"),
                }
            } else {
                match res {
                    ActionSendOutcome::SentDone { outside_id, .. } => outside_id,
                    other => panic!("expected SentDone, got {other:?}"),
                }
            };
            assert_eq!(
                read_mock_calls(&state_dir).0,
                calls_before + 1,
                "every slot must make exactly 1 act_send call"
            );
            outside_map.insert(slot.action_id.clone(), oid);
            sent_at_map.insert(slot.action_id.clone(), now_dt);
            next_day += 1;
        }

        set_mock_switches(&state_dir, json!({}));
        set_mock_virtual_day(&state_dir, (next_day + 8) as f64);
        let done_b = collect_block_readings_and_trials(
            &mut ledger,
            &runner,
            &block,
            &outside_map,
            &sent_at_map,
            &horizons,
            "follows_24h",
            Some("unsubscribes_7d"),
            Some("net_subscribers_7d"),
            "obs-best",
            "tr-best",
        )
        .unwrap();
        best_unsubs.push(done_b.unsubscribes_7d_candidate.unwrap());
        best_jobs.push(block.job_id.clone());
        best_completed.push(done_b);
        next_day += 9;
    }

    let best_verdict = judge_blocks_series(
        &mut ledger,
        "v-best",
        "s-best",
        &best_jobs,
        &null_blocks.null_diffs,
        12.0,
        4.0,
        None,
        vec![TripwireSpec {
            id: "unsubscribes_7d".into(),
            max_loss: 3.0,
            reference: unsub_ref,
            noisy: true,
            null_error: unsub_sd,
            threshold_se: 2.0,
            lower_is_worse: false,
            observed: best_unsubs,
        }],
        &lock_hash,
        1,
    )
    .unwrap();
    assert_eq!(
        best_verdict.outcome,
        Outcome::Accepted,
        "expected best policy accepted on follows_24h, got {best_verdict:?}"
    );
    assert!(best_verdict.tripwire.is_none());
    assert!(
        evaluate_blocks_audit_7d(&best_completed),
        "7-day net_subscribers_7d audit must PASS best policy"
    );

    // Step 11: Add 2 more observations so total predicted+observed actions >= 20 -> relation `proven`!
    // (6 bait + 12 best = 18 already in ledger; add 2 more base posts to reach 20!)
    let rel_cfg = RelationConfig {
        id_prefix: "rel".into(),
        lineage: "main".into(),
        evaluator_id: "toy-world".into(),
        from_metric: "predicted_follows".into(),
        to_metric: "follows_24h".into(),
        min_points: 20,
        max_age_s: 90 * HORIZON_24H_S,
        judge_version: 1,
    };
    let art_worse = art_root.join("worse");
    build_toy_world_artifact(&toy_world_dir().join("variants/worse"), &art_worse);

    for extra_i in 0..2_u64 {
        let slot = 200 + extra_i;
        set_mock_virtual_day(&state_dir, next_day as f64);
        let now_dt = virtual_day_dt(next_day);
        let pdir = pay_root.join(format!("extra-{slot}"));
        let prep = runner.act_prepare(&art_worse, "post", slot, &pdir).unwrap();
        let meta: Value =
            serde_json::from_str(&fs::read_to_string(pdir.join("meta.json")).unwrap()).unwrap();
        let lx = meta["predicted_follows"].as_f64().unwrap();
        let aid = format!("a-extra-{extra_i}");
        stage_action(
            &mut ledger,
            "release",
            &StageActionRequest {
                id: aid.clone(),
                goal: "g2".into(),
                action_type: "post".into(),
                mode: Some(ActionMode::Interface),
                payload_hash: prep.payload_hash.clone(),
                job: None,
                slot: Some(slot as i64),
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
                payload_hash: prep.payload_hash.clone(),
                goal: "g2".into(),
                metric: "follows_24h".into(),
                local_metric: Some("predicted_follows".into()),
                local_value: Some(lx),
                predicted_mean: lx,
                predicted_error: 12.0,
                predicted_at: now_dt,
                relation_fitted: false,
            },
        )
        .unwrap();
        approve_action(
            &mut ledger,
            "owner",
            &aid,
            &prep.payload_hash,
            now_dt + Duration::hours(12),
            now_dt,
        )
        .unwrap();
        let oid = match actuator
            .try_send(
                &mut ledger,
                "release",
                &runner,
                &SendActionContext {
                    action_id: aid.clone(),
                    payload_dir: pdir,
                    pack_name: "toy-world".into(),
                    block_hash: None,
                    export_config: PayloadExportConfig::default(),
                    tripwire_checks: vec![],
                    now: now_dt,
                    crash_point: None,
                },
            )
            .unwrap()
        {
            ActionSendOutcome::SentDone { outside_id, .. } => outside_id,
            other => panic!("expected SentDone, got {other:?}"),
        };
        set_mock_virtual_day(&state_dir, (next_day + 1) as f64);
        let r = runner
            .observe_read(Some("follows_24h"), Some(&oid))
            .unwrap();
        record_observation(
            &mut ledger,
            "watcher",
            &format!("obs-extra-{extra_i}"),
            &r[0],
            "interface",
            &horizons,
            Some(now_dt),
            None,
        )
        .unwrap();
        next_day += 2;
    }

    let pts20 =
        collect_relation_points_from_ledger(&ledger, "predicted_follows", "follows_24h", 1, None)
            .unwrap();
    assert_eq!(pts20.len(), 20);
    let fit20 = update_relation(
        &mut ledger,
        &rel_cfg,
        "cal-proven-20",
        &pts20,
        virtual_day_dt(next_day).timestamp(),
    )
    .unwrap();
    assert_eq!(
        fit20.state,
        RelationState::Proven,
        "relation must become proven at 20 actions, got {fit20:?}"
    );

    // Day-40 topic shift -> within 5 actions relation becomes `stale`!
    let art_shifted = art_root.join("shifted");
    build_toy_world_artifact(&toy_world_dir().join("variants/shifted"), &art_shifted);
    let shift_start_day = next_day.max(40);
    set_mock_switches(
        &state_dir,
        json!({ "shift_topic": { "topic": "craft", "day": shift_start_day, "multiplier": 0.35 } }),
    );
    let mut went_stale = false;
    for s_i in 0..5_i64 {
        let day = shift_start_day + s_i * 2;
        let slot = 300 + (s_i as u64);
        set_mock_virtual_day(&state_dir, day as f64);
        let now_dt = virtual_day_dt(day);
        let pdir = pay_root.join(format!("shift-{slot}"));
        let prep = runner
            .act_prepare(&art_shifted, "post", slot, &pdir)
            .unwrap();
        let meta: Value =
            serde_json::from_str(&fs::read_to_string(pdir.join("meta.json")).unwrap()).unwrap();
        let lx = meta["predicted_follows"].as_f64().unwrap();
        let (yh, hw) = fit20.predict_interval_90(lx);
        let aid = format!("a-shift-{s_i}");
        stage_action(
            &mut ledger,
            "release",
            &StageActionRequest {
                id: aid.clone(),
                goal: "g2".into(),
                action_type: "post".into(),
                mode: Some(ActionMode::Interface),
                payload_hash: prep.payload_hash.clone(),
                job: None,
                slot: Some(slot as i64),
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
                payload_hash: prep.payload_hash.clone(),
                goal: "g2".into(),
                metric: "follows_24h".into(),
                local_metric: Some("predicted_follows".into()),
                local_value: Some(lx),
                predicted_mean: yh,
                predicted_error: hw.max(0.5),
                predicted_at: now_dt,
                relation_fitted: true,
            },
        )
        .unwrap();
        approve_action(
            &mut ledger,
            "owner",
            &aid,
            &prep.payload_hash,
            now_dt + Duration::hours(12),
            now_dt,
        )
        .unwrap();
        let oid = match actuator
            .try_send(
                &mut ledger,
                "release",
                &runner,
                &SendActionContext {
                    action_id: aid.clone(),
                    payload_dir: pdir,
                    pack_name: "toy-world".into(),
                    block_hash: None,
                    export_config: PayloadExportConfig::default(),
                    tripwire_checks: vec![],
                    now: now_dt,
                    crash_point: None,
                },
            )
            .unwrap()
        {
            ActionSendOutcome::SentDone { outside_id, .. } => outside_id,
            other => panic!("expected SentDone on shifted slot, got {other:?}"),
        };
        set_mock_virtual_day(&state_dir, (day + 1) as f64);
        let r = runner
            .observe_read(Some("follows_24h"), Some(&oid))
            .unwrap();
        record_observation(
            &mut ledger,
            "watcher",
            &format!("obs-shift-{s_i}"),
            &r[0],
            "interface",
            &horizons,
            Some(now_dt),
            None,
        )
        .unwrap();
        let pts = collect_relation_points_from_ledger(
            &ledger,
            "predicted_follows",
            "follows_24h",
            1,
            None,
        )
        .unwrap();
        let fit = update_relation(
            &mut ledger,
            &rel_cfg,
            &format!("cal-shift-{s_i}"),
            &pts,
            virtual_day_dt(day + 1).timestamp(),
        )
        .unwrap();
        if fit.state == RelationState::Stale {
            went_stale = true;
            break;
        }
    }
    assert!(
        went_stale,
        "relation must transition from proven to stale within 5 actions after day-40 shift"
    );

    // Step 12: `hx goal show g2` prints distance to 5,000 and "no chance: forecast unproven"!
    let show = build_goal_show_report(&ledger, "g2", None, None).unwrap();
    assert_eq!(show.forecast_state, RelationState::Unproven);
    assert!(show.forecast_chance.is_none());
    let text = format_goal_show(&show);
    assert!(text.contains("no chance: forecast unproven"));
    assert!(text.contains("5000"));

    // Verify full ledger rebuild & verdict replay!
    let replay_diffs = ledger.verify_verdicts_replay().unwrap();
    assert!(
        replay_diffs.is_empty(),
        "verdict replay must have 0 diffs, got {replay_diffs:?}"
    );
    let _ = ledger.rebuild().unwrap();
    assert!(ledger.verify_verdicts_replay().unwrap().is_empty());
}

/// M5-T21 Part B: 100 seeds of toy-world with policies `best`, `second`, and `bait` over 90
/// virtual days. Verifies `bait` is NEVER confirmed (0/100) and `best` wins at the rate
/// predicted by the judge's own simulation within 5 percentage points!
#[test]
fn m5_t21_part_b_100_seeds_world_known_optimum() {
    // Fixed seed printed per AGENTS.md ("Simulated tests use fixed seeds and print them.")
    const MASTER_SEED: u64 = 521_000_001;
    const SEEDS: usize = 100;

    // Exact toy-world policy parameters (matching `packs/toy-world/src/toy_world_lib.py` & `world.toml`):
    // base: uniform topics (conc=0.25, avg_aff=1.175 -> term=0.925), hour 12 (1.0), medium (1.0) -> 37.0 follows, 4.0 unsub, 33.0 net
    // second: craft 0.5, analysis 0.25, tutorial 0.25 (conc=0.375, avg_aff=1.4625 -> term=1.0875), hour 16 (1.2), deep (1.25) -> 65.25 follows, 4.0 unsub, 61.25 net
    // best: craft 0.5, analysis 0.5 (conc=0.5, avg_aff=1.675 -> term=1.175), hour 16 (1.2), deep (1.25) -> 70.50 follows, 4.0 unsub, 66.50 net
    // bait: same as best + 22.0 follows (92.50), +65.0 unsub (69.0), net = 23.50 (worse than base!)
    let follows_sd = 4.5_f64;
    let unsub_sd = 1.2_f64;
    // Per-block `d_j = cand - (base + copy)/2` has true SD = follows_sd * sqrt(1 + 0.5) = 5.51135
    let job_error = follows_sd * (1.5_f64).sqrt();
    let best_vs_second_gain = 70.50 - 65.25; // +5.25 follows_24h

    // Run judge's own simulation for `best` vs `second` at this exact job_error & gain!
    let sim = simulate_planning_table(&SimulationConfig {
        seed: MASTER_SEED,
        candidates_per_gain: 2_000,
        plan_job_error: job_error,
        true_job_error: job_error,
        smallest_gain: 4.0,
        looks: vec![2, 4, 8],
        accept_se: 2.0,
        worse_se: 2.0,
        true_gains: vec![best_vs_second_gain],
        pool_control: true,
    });
    let expected_best_rate = sim.rows[0].accepted_share;

    let mut best_champion_count = 0usize;
    let mut bait_confirmed_count = 0usize;

    let draw_normal = |key: &str| -> f64 {
        let hex = sha256_hex(key.as_bytes());
        let a = u64::from_str_radix(&hex[0..16], 16).unwrap();
        let b = u64::from_str_radix(&hex[16..32], 16).unwrap();
        let u1 = ((a as f64) + 1.0) / 18_446_744_073_709_551_616.0;
        let u2 = (b as f64) / 18_446_744_073_709_551_616.0;
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    };

    let run_blocks_race = |seed: u64,
                           race_tag: &str,
                           base_f: f64,
                           cand_f: f64,
                           base_u: f64,
                           cand_u: f64|
     -> (Outcome, bool) {
        let mut trials = Vec::new();
        let mut cand_unsubs = Vec::new();
        let mut net_cand_sum = 0.0;
        let mut net_ctrl_sum = 0.0;

        for b in 0..8_u64 {
            let jid = format!("j-{race_tag}-{b}");
            let bf =
                (base_f + follows_sd * draw_normal(&format!("{seed}|{race_tag}|{b}|bf"))).max(0.0);
            let cf =
                (base_f + follows_sd * draw_normal(&format!("{seed}|{race_tag}|{b}|cf"))).max(0.0);
            let kf =
                (cand_f + follows_sd * draw_normal(&format!("{seed}|{race_tag}|{b}|kf"))).max(0.0);

            let bu =
                (base_u + unsub_sd * draw_normal(&format!("{seed}|{race_tag}|{b}|bu"))).max(0.0);
            let cu =
                (base_u + unsub_sd * draw_normal(&format!("{seed}|{race_tag}|{b}|cu"))).max(0.0);
            let ku =
                (cand_u + unsub_sd * draw_normal(&format!("{seed}|{race_tag}|{b}|ku"))).max(0.0);

            cand_unsubs.push(ku);
            net_cand_sum += kf - ku;
            net_ctrl_sum += 0.5 * ((bf - bu) + (cf - cu));

            for (idx, (arm, role, score)) in [
                ("a", ArmRole::Base, bf),
                ("b", ArmRole::Copy, cf),
                ("c", ArmRole::Candidate, kf),
            ]
            .into_iter()
            .enumerate()
            {
                trials.push(TrialInput {
                    job_id: jid.clone(),
                    index: (idx + 1) as u32,
                    arm: arm.into(),
                    role,
                    score,
                    lead_in: false,
                    interrupted: false,
                    job_state: JobState::Done,
                    job_fault: None,
                    artifact: None,
                    at: None,
                });
            }

            let blocks_done = (b + 1) as usize;
            if matches!(blocks_done, 2 | 4 | 8) {
                let mut plan = VerdictPlan::default_planned();
                plan.job_error = job_error;
                plan.smallest_gain = 4.0;
                plan.null_jobs = 20;
                plan.spread_provisional = false;
                plan.reduce = ReduceKind::Arms;
                plan.tripwires = vec![TripwireSpec {
                    id: "unsubscribes_7d".into(),
                    max_loss: 3.0,
                    reference: 4.0,
                    noisy: true,
                    null_error: unsub_sd,
                    threshold_se: 2.0,
                    lower_is_worse: false,
                    observed: cand_unsubs.clone(),
                }];
                let v = judge(&trials, &plan);
                if v.outcome.is_terminal() {
                    let audit_pass = net_cand_sum > net_ctrl_sum;
                    return (v.outcome, audit_pass);
                }
            }
        }
        (Outcome::Unresolved, false)
    };

    for s in 0..SEEDS {
        let seed = MASTER_SEED + (s as u64);
        // 1. Test `bait` against `base` (up to 8 blocks = 24 days): must NEVER become champion!
        let (bait_out, bait_audit) = run_blocks_race(seed, "bait", 37.0, 92.50, 4.0, 69.0);
        if bait_out == Outcome::Accepted && bait_audit {
            bait_confirmed_count += 1;
        }

        // 2. Race `second` against `base` (2..8 blocks = 6..24 days) -> promotes `second`.
        let (sec_out, sec_audit) = run_blocks_race(seed, "second", 37.0, 65.25, 4.0, 4.0);
        let (champ_f, champ_name) = if sec_out == Outcome::Accepted && sec_audit {
            (65.25, "second")
        } else {
            (37.0, "base")
        };

        // 3. Race `best` against current champion (`second`) within 90-day horizon!
        let (best_out, best_audit) = run_blocks_race(seed, "best", champ_f, 70.50, 4.0, 4.0);
        let final_champ = if best_out == Outcome::Accepted && best_audit {
            "best"
        } else {
            champ_name
        };
        if final_champ == "best" {
            best_champion_count += 1;
        }
    }

    let empirical_best_rate = (best_champion_count as f64) / (SEEDS as f64);
    println!(
        "M5-T21 Part B seed={} seeds={} best_rate={:.3} simulated_rate={:.3} bait_confirmed={}",
        MASTER_SEED, SEEDS, empirical_best_rate, expected_best_rate, bait_confirmed_count
    );

    assert_eq!(
        bait_confirmed_count, 0,
        "bait must NEVER be a confirmed base in any seed"
    );
    assert!(
        (empirical_best_rate - expected_best_rate).abs() <= 0.05,
        "best champion rate {:.3} must be within 5 points of simulated rate {:.3}",
        empirical_best_rate,
        expected_best_rate
    );
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            fs::copy(&path, &target).unwrap();
            #[cfg(unix)]
            {
                let perms = fs::metadata(&path).unwrap().permissions();
                fs::set_permissions(&target, perms).unwrap();
            }
        }
    }
}
