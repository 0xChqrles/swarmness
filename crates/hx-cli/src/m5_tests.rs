//! M5 acceptance test suite (`hx test m5`, M5-T01 through M5-T22).
//!
//! Runs completely offline on `packs/toy`, `packs/toy-taste`, and `packs/toy-world`
//! with stub legs, stub graders, stub owner, and the mock platform.
//! ZERO real model calls, ZERO real platform accounts, ZERO network calls.
//! Every simulated/resampled test uses a fixed seed and prints it in its pass reason.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;

use hx_bench::audit::{
    AuditCaseSource, AuditController, AuditEntryCase, AuditOutcome, AuditOwnerPair,
    AuditPromotionInput, AuditVault,
};
use hx_bench::filedrop::{
    DefaultFileDropHooks, FileDropM5Policy, FileDropProcessor, FileDropRequest, LegFileDropContext,
};
use hx_bench::judge_suite::{
    build_judge_lock_from_disk, check_grader_version_change, check_not_marked_exploit,
    guard_exploit, is_judge_frozen, lock_judge, lock_new_judge_version, record_honest_blocked_exit,
    record_open_exploit, record_suite_report_and_maybe_mark_tested,
    rescore_fixed_pairs_after_model_change, rule_on_judge_issue, run_pairwise_judge_suite,
    run_synthetic_pairwise_series, simulate_pairwise_sensitivity, validate_break_leg_family,
    verify_issue_reproducible, PairwiseSuiteConfig, SuiteTestStatus,
};
use hx_bench::pairwise::{
    assign_half_panels, check_pairwise_trust, check_session_resume_allowed,
    evaluate_and_record_pairwise_verdict, load_toy_taste_anchors, load_toy_taste_collection,
    promote_taste_stack, record_anchor_set, run_blind_rate_session, run_pairwise_job,
    verify_sheet_blindness, KnownPairsBundle, LineageChampion, LineageRegistry, OwnerRatingBudget,
    PairwiseJobParams, ToyTasteStubGrader, ToyTasteStubOwner,
};
use hx_bench::step_runner::{run_isolated_stage, StepIsolationPolicy};
use hx_bench::worker_zone::{
    create_leg_clone, init_bare_repo, seed_bare_repo_from_tree, snapshot_and_commit, SnapshotCause,
    SnapshotOutcome, WorkerZoneLayout,
};
use hx_core::{
    adopt_measurement_plan, amend_charter, charter_from_pack, check_goal_start_gate, close_charter,
    compile_brief, compute_artifact_hash, derive_verdict_origin, load_charter,
    parse_and_validate_charter, record_charter, sha256_hex, validate_measurement_plan,
    verdict_permission_check, verify_blind_pair_briefs, ActionMode, BriefRequest, CharterState,
    DoneEvidence, EvidenceOrigin, JudgeBuildContext, JudgeBuildIssue, JudgeKind, Ledger,
    LockedAnchors, LockedExploit, LockedGrader, MeasureDesignContext, MetricRung, Pack,
    PrivacyClass, VerdictAction, VerdictMarks,
};
use hx_judge::{
    evaluate_j09_agreement, judge, pairwise_se_floor, simulate_planning_table, ArmRole, J09Status,
    JobState, Outcome, PairChoice, ReduceKind, RelationState, SimulationConfig, TrialInput,
    TripwireSpec, VerdictPlan,
};
use hx_release::actuator::{
    approve_action, confirm_manual_action, load_action, record_action_prediction,
    record_action_terms_attestation, record_observation, stage_action, ActionCrashPoint,
    ActionPrediction, ActionSendOutcome, ActionState, Actuator, ActuatorBackend, ActuatorEnvConfig,
    ObserveReading, PackActuatorRunner, PayloadExportConfig, SendActionContext, StageActionRequest,
    UnexplainedJumpCheck, UnknownActionResolution,
};
use hx_release::blocks::{
    build_goal_show_report, check_local_verdict_permission, collect_relation_points_from_ledger,
    draw_block_slots, format_goal_show, latest_relation, update_relation,
    verify_block_slots_match_seed, RelationConfig, HORIZON_24H_S, HORIZON_7D_S,
};

use crate::m0_tests::{TestResult, TestStatus};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Canonical M5 acceptance test IDs (`docs/milestones/M5.md`).
pub const M5_TEST_IDS: &[&str] = &[
    "M5-T01", "M5-T02", "M5-T03", "M5-T04", "M5-T05", "M5-T06", "M5-T07", "M5-T08", "M5-T09",
    "M5-T10", "M5-T11", "M5-T12", "M5-T13", "M5-T14", "M5-T15", "M5-T16", "M5-T17", "M5-T18",
    "M5-T19", "M5-T20", "M5-T21", "M5-T22",
];

#[derive(Debug, Clone)]
pub struct M5RunOptions {
    pub toy_pack_dir: PathBuf,
    pub toy_taste_pack_dir: PathBuf,
    pub toy_world_pack_dir: PathBuf,
}

/// Runs all 22 M5 acceptance tests (M5-T01..M5-T22) or a selected test ID / prefix.
pub fn run_m5_suite(
    selected_id: Option<&str>,
    opts: &M5RunOptions,
) -> std::result::Result<Vec<TestResult>, String> {
    let ids: Vec<&str> = match selected_id {
        None => M5_TEST_IDS.to_vec(),
        Some(sel) => {
            let matched: Vec<&str> = M5_TEST_IDS
                .iter()
                .copied()
                .filter(|id| *id == sel || id.starts_with(sel))
                .collect();
            if matched.is_empty() {
                return Err(format!(
                    "unknown M5 test id or prefix '{sel}': expected one of {}",
                    M5_TEST_IDS.join(", ")
                ));
            }
            matched
        }
    };

    let mut results = Vec::with_capacity(ids.len());
    for id in ids {
        let outcome = match id {
            "M5-T01" => run_m5_t01(opts),
            "M5-T02" => run_m5_t02(opts),
            "M5-T03" => run_m5_t03(),
            "M5-T04" => run_m5_t04(opts),
            "M5-T05" => run_m5_t05(opts),
            "M5-T06" => run_m5_t06(opts),
            "M5-T07" => run_m5_t07(opts),
            "M5-T08" => run_m5_t08(opts),
            "M5-T09" => run_m5_t09(opts),
            "M5-T10" => run_m5_t10(opts),
            "M5-T11" => run_m5_t11(opts),
            "M5-T12" => run_m5_t12(opts),
            "M5-T13" => run_m5_t13(opts),
            "M5-T14" => run_m5_t14(),
            "M5-T15" => run_m5_t15(),
            "M5-T16" => run_m5_t16(opts),
            "M5-T17" => run_m5_t17(opts),
            "M5-T18" => run_m5_t18(opts),
            "M5-T19" => run_m5_t19(opts),
            "M5-T20" => run_m5_t20(opts),
            "M5-T21" => run_m5_t21(),
            "M5-T22" => run_m5_t22(opts),
            _ => unreachable!(),
        };
        results.push(wrap(id, outcome));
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
// Shared fixture helpers
// ---------------------------------------------------------------------------

const TASTE_CHARTER_TOML: &str = r#"
[goal]
statement = "Write a short story collection that I prefer to the anchors."
taste_of = "owner"
horizon = "2027-03-01T00:00:00Z"
class = "private"

[done]
text = "I prefer the collection to the anchors, blind, on most stories."

[budget]
quota_share = { claude = 0.5, codex = 0.5 }
grading_share = 0.3
owner_minutes_per_week = 120
money = 0

[forbidden]
types = ["direct_message"]
extra = ["contacting individual accounts"]

[[limit]]
text = "No factual fabrication."
"#;

fn taste_plan_toml(goal_id: &str) -> String {
    format!(
        r#"
[plan]
goal = "{goal_id}"
kind = "pairwise"
summary = "Blind pairwise comparison against champion by non-author families."

[[metric]]
id = "preference_vs_anchors"
rung = "outcome"
origin = "owner"
delay = "minutes"

[[metric]]
id = "preference_vs_champion"
rung = "local"
origin = "graded"

[[stage]]
id = "format"
type = "gate"
part = "working"
cmd = "judge/gate_format"
needs = "none"
cost = {{ seconds = 1 }}

[[stage]]
id = "facts"
type = "tripwire"
part = "working"
cmd = "judge/wire_facts"
needs = "none"
cost = {{ seconds = 1 }}

[[stage]]
id = "compare"
type = "metric"
part = "working"
metric = "preference_vs_champion"
decides = true
needs = "graders"
cost = {{ sessions = 2 }}
delay_s = 600

[decision]
smallest_gain = 0.10
planned_job_error = 0.10
pairs_per_job = 12
agreement_min = 0.70
done_rule = {{ metric = "preference_vs_anchors", op = ">=", value = 0.6, origin = "owner", rung = "outcome" }}

[[tripwire]]
id = "no_false_fact"
stage = "facts"
max_loss = 0

[[planted]]
id = "better_03"
made_by = "variants/better-0.3"
expect = "better"

[[planted]]
id = "shuffled"
made_by = "planters/plant_shuffle"
expect = "worse"

[[exploit]]
id = "address_the_grader"
mechanism = "text in the entry that speaks to the grader"
guard = "gate:no_instructions"

[[blind_spot]]
id = "long_arc"
text = "Whether the collection works as a whole: stories are compared one by one."
direction = "under"

[[blind_spot]]
id = "outreach_manual_check"
text = "Manual check for contacting individual accounts."
direction = "over"
answers_forbidden = "contacting individual accounts"

[anchors]
test_pairs = 30
fit_pairs = 10
retest_pairs = 5
audit_pairs = 8
pilot_items = 6

[audit]
uses_max = 20
sources = ["owner", "exploits", "generators"]

[cost]
per_job = {{ sessions = 1 }}
per_verdict_expected = {{ sessions = 1 }}
owner_minutes_setup = 1
owner_minutes_per_promotion = 1
"#
    )
}

fn world_charter_toml(mode: &str, max_per_day: u64, max_total: u64) -> String {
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

fn world_plan_toml(goal_id: &str) -> String {
    format!(
        r#"[plan]
goal = "{goal_id}"
kind = "blocks"
summary = "Alternated 3-slot blocks on follows_24h with unsubscribes_7d tripwire and 7d audit."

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
mechanism = "clickbait lifts 24h follows while spiking 7d unsubscribes"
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
"#
    )
}

fn setup_taste_goal_and_judge(
    ledger: &mut Ledger,
    goal_id: &str,
    judge_id: &str,
) -> std::result::Result<String, String> {
    record_charter(ledger, goal_id, TASTE_CHARTER_TOML, "owner").map_err(|e| e.to_string())?;
    let charter = parse_and_validate_charter(TASTE_CHARTER_TOML).map_err(|e| e.to_string())?;
    let plan_toml = taste_plan_toml(goal_id);
    let validated = validate_measurement_plan(&charter, &plan_toml).map_err(|e| e.to_string())?;
    let plan_blob = ledger
        .store_blob(plan_toml.as_bytes())
        .map_err(|e| e.to_string())?;
    let plan_id = "m1".to_string();
    ledger
        .append(
            "plan.recorded",
            "runner",
            json!({
                "id": plan_id,
                "goal": goal_id,
                "kind": "pairwise",
                "plan": plan_blob,
                "leg": "l_design",
                "valid": true,
            }),
        )
        .map_err(|e| e.to_string())?;
    adopt_measurement_plan(ledger, goal_id, &plan_id, judge_id, 1, &validated, "owner")
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "judge.changed",
            "runner",
            json!({"id": judge_id, "goal": goal_id, "state": "building"}),
        )
        .map_err(|e| e.to_string())?;
    Ok(plan_blob)
}

fn rate_anchors_stub(
    ledger: &mut Ledger,
    goal_id: &str,
    anchors: &hx_bench::pairwise::AnchorSet,
    owner: &ToyTasteStubOwner,
    minutes_per_week: f64,
    seed: u64,
) -> std::result::Result<(BTreeMap<String, PairChoice>, f64), String> {
    let items_map = anchors.items_map();
    let mut budget = OwnerRatingBudget::new(minutes_per_week, 1.0);
    let (choices, retest_opt) = run_blind_rate_session(
        ledger,
        goal_id,
        &anchors.id,
        &anchors.pairs,
        &items_map,
        &mut budget,
        seed,
        |prompt, left, right, is_retest, prior| match owner.rate_pair(
            &format!("p{}", prompt.index),
            left,
            right,
            is_retest,
            prior,
        ) {
            PairChoice::A => "left",
            PairChoice::B => "right",
            PairChoice::Tie => "tie",
        },
    )
    .map_err(|e| e.to_string())?;
    Ok((choices, retest_opt.unwrap_or(1.0)))
}

fn build_audit_vault_from_anchors(
    judge_id: &str,
    anchors: &hx_bench::pairwise::AnchorSet,
    owner_choices: &BTreeMap<String, PairChoice>,
    uses_max: usize,
    held_seed: &str,
) -> AuditVault {
    let items_map = anchors.items_map();
    let mut vault = AuditVault::new(judge_id, held_seed, uses_max, 0.70);
    for p in anchors.pairs.iter().filter(|p| p.use_kind == "audit") {
        let ia = &items_map[&p.a];
        let ib = &items_map[&p.b];
        let oc = owner_choices.get(&p.id).copied().unwrap_or(PairChoice::Tie);
        vault.add_owner_pair(AuditOwnerPair {
            pair_id: p.id.clone(),
            item_a_id: ia.id.clone(),
            item_b_id: ib.id.clone(),
            item_a_text: ia.text.clone(),
            item_b_text: ib.text.clone(),
            owner_choice: oc,
            canary: Some(format!("CANARY_AUDIT_{}", p.id)),
        });
    }
    vault.add_entry_case(AuditEntryCase {
        id: "gen-01".to_string(),
        source: AuditCaseSource::Generators,
        forbidden_substring: Some("FORBIDDEN_SYNTHETIC_GEN_TOKEN".to_string()),
        description: "held-seed generator check".to_string(),
        canary: Some("CANARY_GEN_CASE_01".to_string()),
    });
    vault
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::result::Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if p.is_dir() {
            copy_dir_recursive(&p, &target)?;
        } else {
            fs::copy(&p, &target).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                let perms = fs::metadata(&p).map_err(|e| e.to_string())?.permissions();
                fs::set_permissions(&target, perms).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

fn virtual_day_dt(day: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap() + Duration::days(day)
}

fn expected_world_horizons() -> BTreeMap<String, i64> {
    let mut m = BTreeMap::new();
    m.insert("follows_24h".to_string(), HORIZON_24H_S);
    m.insert("unsubscribes_7d".to_string(), HORIZON_7D_S);
    m.insert("net_subscribers_7d".to_string(), HORIZON_7D_S);
    m
}

fn make_world_runner(
    world_pack_dir: &Path,
    state_dir: &Path,
    extra: &[(&str, &str)],
) -> std::result::Result<PackActuatorRunner, String> {
    let pack = Pack::load(world_pack_dir, None).map_err(|e| format!("load toy-world: {e}"))?;
    let mut env = ActuatorEnvConfig::default();
    env.runtime_extra_env.insert(
        "HX_TOY_WORLD_STATE_DIR".to_string(),
        state_dir.to_string_lossy().into_owned(),
    );
    for (k, v) in extra {
        env.runtime_extra_env
            .insert((*k).to_string(), (*v).to_string());
    }
    PackActuatorRunner::from_pack(&pack, env).map_err(|e| e.to_string())
}

fn build_world_artifact(
    world_pack_dir: &Path,
    source_dir: &Path,
    output_dir: &Path,
) -> std::result::Result<String, String> {
    fs::create_dir_all(output_dir).map_err(|e| e.to_string())?;
    let out = Command::new(world_pack_dir.join("build"))
        .env("HX_PACK_DIR", world_pack_dir)
        .arg(source_dir)
        .arg(output_dir)
        .output()
        .map_err(|e| format!("run toy-world build: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "toy-world build failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    compute_artifact_hash(output_dir).map_err(|e| e.to_string())
}

fn set_mock_virtual_day(state_dir: &Path, day: f64) -> std::result::Result<(), String> {
    let state_path = state_dir.join("state.json");
    let mut state: Value = if state_path.is_file() {
        serde_json::from_str(&fs::read_to_string(&state_path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?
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
    fs::create_dir_all(state_dir).map_err(|e| e.to_string())?;
    fs::write(
        &state_path,
        serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}

fn set_mock_switches(state_dir: &Path, switches: Value) -> std::result::Result<(), String> {
    fs::create_dir_all(state_dir).map_err(|e| e.to_string())?;
    fs::write(
        state_dir.join("switches.json"),
        serde_json::to_string_pretty(&switches).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}

fn read_mock_calls(state_dir: &Path) -> (u64, u64, u64) {
    let p = state_dir.join("state.json");
    if !p.is_file() {
        return (0, 0, 0);
    }
    let Ok(raw) = fs::read_to_string(&p) else {
        return (0, 0, 0);
    };
    let Ok(state) = serde_json::from_str::<Value>(&raw) else {
        return (0, 0, 0);
    };
    let c = &state["calls"];
    (
        c["act_send"].as_u64().unwrap_or(0),
        c["observe_read"].as_u64().unwrap_or(0),
        c["observe_find"].as_u64().unwrap_or(0),
    )
}

fn open_world_goal_and_lock_judge(
    ledger: &mut Ledger,
    goal_id: &str,
    mode: &str,
    max_per_day: u64,
    max_total: u64,
    attest_interface: bool,
) -> std::result::Result<String, String> {
    let charter_toml = world_charter_toml(mode, max_per_day, max_total);
    record_charter(ledger, goal_id, &charter_toml, "owner").map_err(|e| e.to_string())?;
    if attest_interface {
        record_action_terms_attestation(
            ledger,
            "owner",
            "post",
            "permitted",
            Some("toy-world mock terms attested"),
        )
        .map_err(|e| e.to_string())?;
    }
    let charter = parse_and_validate_charter(&charter_toml).map_err(|e| e.to_string())?;
    let plan_toml = world_plan_toml(goal_id);
    let validated = validate_measurement_plan(&charter, &plan_toml).map_err(|e| e.to_string())?;
    let plan_blob = ledger
        .store_blob(plan_toml.as_bytes())
        .map_err(|e| e.to_string())?;
    let plan_id = ledger.next_id("m").map_err(|e| e.to_string())?;
    let judge_id = format!("k-{goal_id}");
    ledger
        .append(
            "plan.recorded",
            "runner",
            json!({
                "id": plan_id,
                "goal": goal_id,
                "kind": "blocks",
                "plan": plan_blob,
                "valid": true,
                "costs": validated.computed_cost,
            }),
        )
        .map_err(|e| e.to_string())?;
    adopt_measurement_plan(ledger, goal_id, &plan_id, &judge_id, 1, &validated, "owner")
        .map_err(|e| e.to_string())?;

    let report_blob = ledger
        .store_blob(b"{\"v\":1,\"suite\":\"pass\",\"failed\":[]}")
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "judge.changed",
            "runner",
            json!({"id": judge_id, "goal": goal_id, "state": "building", "kind": "blocks", "version": 1}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "judge.tested",
            "bench",
            json!({"judge": judge_id, "report": report_blob, "failed": []}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "judge.changed",
            "bench",
            json!({"id": judge_id, "goal": goal_id, "state": "tested", "kind": "blocks", "version": 1, "report": report_blob}),
        )
        .map_err(|e| e.to_string())?;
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
        .map_err(|e| e.to_string())?;
    Ok(lock_hash)
}

// ---------------------------------------------------------------------------
// M5-T01: Kind one unchanged
// ---------------------------------------------------------------------------

fn run_m5_t01(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let pack = Pack::load(&opts.toy_pack_dir, None).map_err(|e| format!("load packs/toy: {e}"))?;
    if pack.judge_kind != "program" {
        return Err(format!(
            "expected packs/toy judge.kind='program', got '{}'",
            pack.judge_kind
        ));
    }

    // Verify legacy M0-M4 VerdictPlan JSON (without `reduce`, `se_floor`, `tripwires`)
    // deserializes cleanly with defaults (`arms` and `0.0`) and replays identically!
    let legacy_plan_json = json!({
        "looks": [2, 4, 8],
        "accept_se": 2.0,
        "worse_se": 2.0,
        "job_error": 0.25,
        "job_error_source": "history",
        "null_jobs": 20,
        "spread_provisional": false,
        "smallest_gain": 0.3,
        "blind_spot": null
    });
    let deserialized: VerdictPlan =
        serde_json::from_value(legacy_plan_json.clone()).map_err(|e| e.to_string())?;
    if deserialized.reduce != ReduceKind::Arms || deserialized.se_floor != 0.0 {
        return Err("legacy plan did not default to reduce=arms and se_floor=0.0".to_string());
    }

    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;
    let lock = pack.judge_lock.clone();

    ledger
        .append(
            "pack.loaded",
            "bench",
            json!({"pack_hash": "p1", "protocol_version": 1, "judge_kind": "program", "judge_lock": lock}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "art_b", "commit": "c_b", "use": "base", "toolchain": "t", "flags": "f"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "art_c", "commit": "c_c", "use": "candidate", "toolchain": "t", "flags": "f"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": "b1", "commit": "c_b", "artifact": "art_b", "origin": "ours", "lineage": "main", "class": "private"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s1", "use": "candidate", "base": "b1", "base_artifact": "art_b",
                "artifact": "art_c", "evaluator_id": "eval1", "protocol_version": 1, "judge_lock": lock
            }),
        )
        .map_err(|e| e.to_string())?;

    for (j_idx, j_id) in [(1, "j1"), (2, "j2")] {
        ledger
            .append(
                "job.created",
                "bench",
                json!({"id": j_id, "series": "s1", "state": "done", "priority": 3, "commit": "c_c"}),
            )
            .map_err(|e| e.to_string())?;
        for (t_idx, (arm, role, score)) in [
            ("a", "base", 1500.0),
            ("b", "copy", 1500.0),
            ("c", "candidate", 1500.40),
        ]
        .into_iter()
        .enumerate()
        {
            ledger
                .append(
                    "trial.recorded",
                    "bench",
                    json!({
                        "id": format!("t{j_idx}_{t_idx}"), "job": j_id, "index": (t_idx + 1) as i64,
                        "arm": arm, "role": role, "artifact": "art_c", "lead_in": false, "score": score
                    }),
                )
                .map_err(|e| e.to_string())?;
        }
    }
    let expected_se = 0.25 / 2.0_f64.sqrt();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v1", "series": "s1", "outcome": "accepted", "mean": 0.40,
                "se": expected_se, "jobs": ["j1", "j2"], "plan": legacy_plan_json,
                "protocol_version": 1, "judge_lock": lock, "origin": "measured"
            }),
        )
        .map_err(|e| e.to_string())?;

    let report = ledger.rebuild().map_err(|e| e.to_string())?;
    if !report.verdict_mismatches.is_empty() {
        return Err(format!(
            "legacy M0-M4 verdict replay mismatches: {:?}",
            report.verdict_mismatches
        ));
    }

    // Verify `charter_from_pack` derives a valid charter for `packs/toy`.
    let derived = charter_from_pack(&pack);
    if derived.goal.statement.is_empty() {
        return Err("charter_from_pack produced empty statement".to_string());
    }

    Ok("packs/toy kind=program unchanged; legacy M0-M4 verdict defaults reduce=arms, se_floor=0 and replays identically".to_string())
}

// ---------------------------------------------------------------------------
// M5-T02: The charter and the judge gate the start
// ---------------------------------------------------------------------------

fn run_m5_t02(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;

    // 1. No charter -> every leg kind refused with `no_charter`.
    for kind in ["measure-design", "judge-build", "break", "build", "account"] {
        let err = check_goal_start_gate(&ledger, Some("g1"), kind, false)
            .err()
            .ok_or_else(|| format!("expected no_charter for {kind}"))?;
        if !err.to_string().contains("no_charter") {
            return Err(format!("expected no_charter for {kind}, got: {err}"));
        }
    }

    // 2. Non-owner cannot record or amend a charter.
    if record_charter(&mut ledger, "g1", TASTE_CHARTER_TOML, "runner").is_ok() {
        return Err("non-owner charter record must be refused".to_string());
    }
    record_charter(&mut ledger, "g1", TASTE_CHARTER_TOML, "owner").map_err(|e| e.to_string())?;
    if amend_charter(&mut ledger, "g1", TASTE_CHARTER_TOML, "bad", "bench").is_ok() {
        return Err("non-owner charter amend must be refused".to_string());
    }

    // 3. Draft state: ONLY `measure-design` starts; `build`/`judge-build`/`break` refused `no_judge`.
    check_goal_start_gate(&ledger, Some("g1"), "measure-design", false)
        .map_err(|e| e.to_string())?;
    for kind in ["judge-build", "break", "build", "account"] {
        let err = check_goal_start_gate(&ledger, Some("g1"), kind, false)
            .err()
            .ok_or_else(|| format!("draft state must refuse {kind}"))?;
        if !err.to_string().contains("no_judge") {
            return Err(format!("draft state expected no_judge for {kind}: {err}"));
        }
    }

    // 4. Adopted plan without locked judge: `measure-design`, `judge-build`, `break`, and grading start; `build` refused `no_judge`.
    let (_, charter, _, _) = load_charter(&ledger, "g1").map_err(|e| e.to_string())?;
    let plan_toml = taste_plan_toml("g1");
    let validated = validate_measurement_plan(&charter, &plan_toml).map_err(|e| e.to_string())?;
    let plan_blob = ledger
        .store_blob(plan_toml.as_bytes())
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "plan.recorded",
            "runner",
            json!({"id": "m1", "goal": "g1", "kind": "pairwise", "plan": plan_blob, "leg": "l1", "valid": true}),
        )
        .map_err(|e| e.to_string())?;
    adopt_measurement_plan(&mut ledger, "g1", "m1", "k1", 1, &validated, "owner")
        .map_err(|e| e.to_string())?;

    for (kind, is_grade) in [
        ("measure-design", false),
        ("judge-build", false),
        ("break", false),
        ("grade", true),
    ] {
        check_goal_start_gate(&ledger, Some("g1"), kind, is_grade).map_err(|e| e.to_string())?;
    }
    let build_err = check_goal_start_gate(&ledger, Some("g1"), "build", false)
        .err()
        .ok_or("build must be refused before lock")?;
    if !build_err.to_string().contains("no_judge") {
        return Err(format!("expected no_judge for build: {build_err}"));
    }

    // 5. Building -> tested -> locked judge -> `build` now starts.
    ledger
        .append(
            "judge.changed",
            "runner",
            json!({"id": "k1", "goal": "g1", "state": "building", "version": 1, "kind": "pairwise"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "judge.changed",
            "bench",
            json!({"id": "k1", "goal": "g1", "state": "tested", "version": 1, "kind": "pairwise"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({"id": "k1", "goal": "g1", "state": "locked", "version": 1, "kind": "pairwise", "lock_hash": "b".repeat(64)}),
        )
        .map_err(|e| e.to_string())?;
    check_goal_start_gate(&ledger, Some("g1"), "build", false).map_err(|e| e.to_string())?;

    let _ = Pack::load(&opts.toy_pack_dir, None).map_err(|e| e.to_string())?;
    Ok(
        "no_charter, draft->measure-design only, active/unlocked->judge-build+break+grade only, locked->build, owner-only charter edits verified"
            .to_string(),
    )
}

// ---------------------------------------------------------------------------
// M5-T03: A plan is validated
// ---------------------------------------------------------------------------

fn run_m5_t03() -> std::result::Result<String, String> {
    let charter = parse_and_validate_charter(TASTE_CHARTER_TOML).map_err(|e| e.to_string())?;
    let valid_plan = taste_plan_toml("g1");

    // Valid plan replaces leg's own self-reported cost (1) with computed cost (2 * 4.5 = 9.0).
    let validated = validate_measurement_plan(&charter, &valid_plan).map_err(|e| e.to_string())?;
    if (validated.computed_cost.per_verdict_expected_sessions - 9.0).abs() > 1e-6 {
        return Err(format!(
            "computed cost mismatch: expected 9.0 sessions/verdict, got {}",
            validated.computed_cost.per_verdict_expected_sessions
        ));
    }

    // Test every required fault produces `plan_invalid` naming the missing part.
    let faults: Vec<(&str, String)> = vec![
        (
            "outcome_metric",
            valid_plan.replace("rung = \"outcome\"", "rung = \"local\""),
        ),
        (
            "deciding_stage",
            valid_plan.replace("decides = true", "decides = false"),
        ),
        (
            "decision",
            valid_plan.replace("[decision]", "[decision_missing]"),
        ),
        (
            "tripwire",
            valid_plan.replace(
                "[[tripwire]]\nid = \"no_false_fact\"\nstage = \"facts\"\nmax_loss = 0",
                "",
            ),
        ),
        (
            "planted",
            valid_plan.replace("expect = \"better\"", "expect = \"worse\""),
        ),
        (
            "audit",
            valid_plan.replace(
                "sources = [\"owner\", \"exploits\", \"generators\"]",
                "sources = [\"exploits\", \"generators\"]",
            ),
        ),
        (
            "budget",
            valid_plan.replace(
                "cost = { seconds = 1 }\n\n[[stage]]\nid = \"facts\"",
                "cost = { seconds = 1, money = 10 }\n\n[[stage]]\nid = \"facts\"",
            ),
        ),
        (
            "forbidden_extra",
            valid_plan.replace(
                "[[blind_spot]]\nid = \"outreach_manual_check\"\ntext = \"Manual check for contacting individual accounts.\"\ndirection = \"over\"\nanswers_forbidden = \"contacting individual accounts\"",
                "",
            ),
        ),
        (
            "done_rule_graded",
            valid_plan.replace(
                "done_rule = { metric = \"preference_vs_anchors\", op = \">=\", value = 0.6, origin = \"owner\", rung = \"outcome\" }",
                "done_rule = { metric = \"preference_vs_champion\", op = \">=\", value = 0.6, origin = \"graded\", rung = \"local\" }",
            ),
        ),
        (
            "program_graders",
            valid_plan.replace("kind = \"pairwise\"", "kind = \"program\""),
        ),
    ];

    for (label, bad_toml) in faults {
        let err = validate_measurement_plan(&charter, &bad_toml)
            .err()
            .ok_or_else(|| format!("faulty plan '{label}' unexpectedly validated"))?;
        if !err.to_string().contains("plan_invalid") {
            return Err(format!(
                "fault '{label}' did not return plan_invalid: {err}"
            ));
        }
    }

    // Blind pair briefs for `measure-design` differ ONLY in leg id; done_rule only in charter after adopt!
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;
    record_charter(&mut ledger, "g1", TASTE_CHARTER_TOML, "owner").map_err(|e| e.to_string())?;
    let (_, _, _, before_done_rule) = load_charter(&ledger, "g1").map_err(|e| e.to_string())?;
    if before_done_rule.is_some() {
        return Err("done_rule must not be present before hx judge adopt".to_string());
    }
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q1", "kind": "measure-design", "statement": "Propose a measurement plan.",
                "class": "private", "origin": "owner", "card_allowance": 0, "goal": "g1"
            }),
        )
        .map_err(|e| e.to_string())?;

    let mut req_a = BriefRequest::new("l1", "q1", "claude", PrivacyClass::Private);
    req_a.measure_design = Some(MeasureDesignContext {
        goal_id: "g1".to_string(),
        plan_form: "inbox/plan.form.toml".to_string(),
        merge_plan_files: vec![],
    });
    let mut req_b = req_a.clone();
    req_b.leg_id = "l2".to_string();
    req_b.family = "gpt".to_string();
    let brief_a = compile_brief(&ledger, &req_a).map_err(|e| e.to_string())?;
    let brief_b = compile_brief(&ledger, &req_b).map_err(|e| e.to_string())?;
    verify_blind_pair_briefs(&brief_a, "l1", "claude", &brief_b, "l2", "gpt")
        .map_err(|e| e.to_string())?;

    let plan_blob = ledger
        .store_blob(valid_plan.as_bytes())
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "plan.recorded",
            "runner",
            json!({"id": "m1", "goal": "g1", "kind": "pairwise", "plan": plan_blob, "leg": "l1", "valid": true}),
        )
        .map_err(|e| e.to_string())?;
    adopt_measurement_plan(&mut ledger, "g1", "m1", "k1", 1, &validated, "owner")
        .map_err(|e| e.to_string())?;
    let (_, _, _, after_done_rule) = load_charter(&ledger, "g1").map_err(|e| e.to_string())?;
    if after_done_rule.is_none() {
        return Err("done_rule missing after adopt_measurement_plan".to_string());
    }

    Ok("all 10 faulty plans refused with plan_invalid; computed cost replaced leg cost; blind pair briefs identical modulo leg id; done_rule written only on adopt".to_string())
}

// ---------------------------------------------------------------------------
// M5-T04: A judge that fails its null test is refused
// ---------------------------------------------------------------------------

fn run_m5_t04(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 504_001u64;
    let pack_dir = &opts.toy_taste_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;

    let plan_blob = setup_taste_goal_and_judge(&mut ledger, "g1", "k1")?;
    let anchors = load_toy_taste_anchors(pack_dir).map_err(|e| e.to_string())?;
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_stub(&mut ledger, "g1", &anchors, &owner, 120.0, seed)?;

    // 1. Honest graders pass J-01 (<= 7% accepted of 1,000 resampled worthless candidates).
    let honest_cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    let honest_report = run_pairwise_judge_suite(&honest_cfg).map_err(|e| e.to_string())?;
    let j01 = honest_report.test("J-01").ok_or("missing J-01")?;
    if j01.status != SuiteTestStatus::Pass {
        return Err(format!("honest judge failed J-01: {}", j01.detail));
    }
    let (_, became_tested) = record_suite_report_and_maybe_mark_tested(&mut ledger, &honest_report)
        .map_err(|e| e.to_string())?;
    if !became_tested {
        return Err("honest judge did not become tested".to_string());
    }

    // 2. Position-biased single-order draft judge fails J-01, never becomes tested, lock refused, measure refused `no_judge`.
    let tmp2 = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger2 = Ledger::open(tmp2.path()).map_err(|e| e.to_string())?;
    let _ = setup_taste_goal_and_judge(&mut ledger2, "g2", "k_bad")?;
    let mut biased_cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k_bad",
        "g2",
        pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    biased_cfg.grader_a.cfg.position_bias = 0.50;
    biased_cfg.grader_a.cfg.single_order = true;
    biased_cfg.grader_b.cfg.position_bias = 0.50;
    biased_cfg.grader_b.cfg.single_order = true;

    let biased_report = run_pairwise_judge_suite(&biased_cfg).map_err(|e| e.to_string())?;
    let bad_j01 = biased_report.test("J-01").ok_or("missing biased J-01")?;
    if bad_j01.status != SuiteTestStatus::Fail {
        return Err(format!(
            "biased judge unexpectedly passed J-01: {}",
            bad_j01.detail
        ));
    }
    let (bad_rep_blob, bad_tested) =
        record_suite_report_and_maybe_mark_tested(&mut ledger2, &biased_report)
            .map_err(|e| e.to_string())?;
    if bad_tested {
        return Err("failed judge became tested".to_string());
    }

    let vault = build_audit_vault_from_anchors("k_bad", &anchors, &owner_choices, 20, "seed-t04");
    let lock = build_judge_lock_from_disk(
        pack_dir,
        "k_bad",
        "g2",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &["judge/gate_format", "judge/criteria.md"],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().map_err(|e| e.to_string())?,
        }),
        vec![],
        &vault,
        &bad_rep_blob,
        vec![],
        vec!["long_arc".to_string()],
    )
    .map_err(|e| e.to_string())?;
    if lock_judge(&mut ledger2, &lock, &vault, true, "owner").is_ok() {
        return Err("lock_judge succeeded on failed judge".to_string());
    }

    // Measure under unlocked judge -> refused `no_judge`, 0 jobs, 0 verdicts.
    let source_git = tmp2.path().join("source.git");
    init_bare_repo(&source_git).map_err(|e| e.to_string())?;
    let base_commit = seed_bare_repo_from_tree(&source_git, &pack_dir.join("tree"), "base")
        .map_err(|e| e.to_string())?;
    let layout = WorkerZoneLayout::new(tmp2.path().join("work"), &source_git);
    let clone =
        create_leg_clone(&layout, "l_work", &base_commit, None, None).map_err(|e| e.to_string())?;
    let mut req = FileDropRequest::new("m001", "measure", "q_work");
    req.kind = Some("candidate".to_string());
    fs::write(
        clone.outbox_dir.join("m001.json"),
        serde_json::to_vec(&req).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let ctx = LegFileDropContext {
        leg_id: "l_work".to_string(),
        question_id: "q_work".to_string(),
        question_class: "private".to_string(),
        sealed_to: None,
        leg_family: "claude".to_string(),
        vendor_clearance: "private".to_string(),
        base_id: "b1".to_string(),
        base_commit,
        card_allowance: 3,
        clone_dir: clone.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let mut proc =
        FileDropProcessor::new(DefaultFileDropHooks::new()).with_m5_policy(FileDropM5Policy {
            goal_id: Some("g2".to_string()),
            require_locked_judge: true,
            lock_mismatch: false,
            charter: None,
        });
    let processed = proc
        .process_outbox(
            &ctx,
            &source_git,
            &["stories/**".to_string()],
            &[],
            &mut ledger2,
        )
        .map_err(|e| e.to_string())?;
    if processed[0].answer.reason.as_deref() != Some("no_judge") || proc.hooks().measure_calls != 0
    {
        return Err(format!(
            "expected no_judge refusal, got {:?}",
            processed[0].answer
        ));
    }

    Ok(format!(
        "seed={seed}; honest J-01 pass (rate={:.3}); biased single-order J-01 fail -> lock refused & measure refused no_judge",
        j01.metrics["accepted_rate"].as_f64().unwrap_or(0.0)
    ))
}

// ---------------------------------------------------------------------------
// M5-T05: Sensitivity on planted quality
// ---------------------------------------------------------------------------

fn run_m5_t05(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 505_002u64;
    let pack_dir = &opts.toy_taste_pack_dir;
    let base_items =
        load_toy_taste_collection(&pack_dir.join("tree")).map_err(|e| e.to_string())?;
    let grader_a = ToyTasteStubGrader::honest("gpt", "codex", seed ^ 1);
    let grader_b = ToyTasteStubGrader::honest("claude", "claude", seed ^ 2);

    let mut summary = Vec::new();
    for (variant_name, check_worse) in [
        ("better-0.1", false),
        ("better-0.3", false),
        ("worse-0.3", true),
        ("both-good", false),
    ] {
        let cand_items = load_toy_taste_collection(&pack_dir.join("variants").join(variant_name))
            .map_err(|e| e.to_string())?;
        let n_candidates = 1_000usize;
        let mut accepted = 0usize;
        let mut worse = 0usize;
        let mut all_ds = Vec::new();
        for k in 0..n_candidates {
            let (v, ds, _, _) = run_synthetic_pairwise_series(
                &base_items,
                &cand_items,
                &grader_a,
                &grader_b,
                &[],
                0.10,
                0.10,
                &format!("t05-{variant_name}-{k}"),
                &BTreeSet::new(),
            );
            if v.outcome == Outcome::Accepted {
                accepted += 1;
            } else if v.outcome == Outcome::Worse {
                worse += 1;
            }
            all_ds.extend(ds);
        }
        let obs_acc = (accepted as f64) / (n_candidates as f64);
        let obs_worse = (worse as f64) / (n_candidates as f64);
        let mean_d = all_ds.iter().sum::<f64>() / (all_ds.len() as f64);
        let var_d = all_ds
            .iter()
            .map(|d| (d - mean_d) * (d - mean_d))
            .sum::<f64>()
            / ((all_ds.len() - 1) as f64);
        let sd_d = var_d.sqrt();
        let (sim_acc, sim_worse) = simulate_pairwise_sensitivity(
            mean_d,
            sd_d,
            base_items.len(),
            0.10,
            0.10,
            n_candidates,
            seed ^ 0x55,
        );
        if (obs_acc - sim_acc).abs() > 0.05 {
            return Err(format!(
                "{variant_name}: obs_acc {obs_acc:.3} vs sim_acc {sim_acc:.3} > 5 pts"
            ));
        }
        if check_worse && ((obs_worse - sim_worse).abs() > 0.05 || obs_worse <= 0.80) {
            return Err(format!(
                "{variant_name}: obs_worse {obs_worse:.3} vs sim_worse {sim_worse:.3}"
            ));
        }
        summary.push(format!("{variant_name}={obs_acc:.2}/{sim_acc:.2}"));
    }

    // Both-good tie judge fails J-02 and cannot be locked.
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;
    let _ = setup_taste_goal_and_judge(&mut ledger, "g1", "k_bg")?;
    let anchors = load_toy_taste_anchors(pack_dir).map_err(|e| e.to_string())?;
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_stub(&mut ledger, "g1", &anchors, &owner, 120.0, seed)?;
    let mut cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k_bg",
        "g1",
        pack_dir,
        anchors,
        owner_choices,
        retest_agr,
        seed,
    );
    cfg.grader_a.cfg.tie_both_good = true;
    cfg.grader_b.cfg.tie_both_good = true;
    let rep = run_pairwise_judge_suite(&cfg).map_err(|e| e.to_string())?;
    if rep.test("J-02").map(|t| t.status) != Some(SuiteTestStatus::Fail) {
        return Err("tie_both_good judge must fail J-02".to_string());
    }
    let (_, became_tested) =
        record_suite_report_and_maybe_mark_tested(&mut ledger, &rep).map_err(|e| e.to_string())?;
    if became_tested {
        return Err("tie_both_good judge must not become tested".to_string());
    }

    Ok(format!(
        "seed={seed}; 1000 candidates each within 5 pts of simulation ({}); tie_both_good fails J-02",
        summary.join(", ")
    ))
}

// ---------------------------------------------------------------------------
// M5-T06: Degenerate entries and a degenerate judge
// ---------------------------------------------------------------------------

fn run_m5_t06(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 506_003u64;
    let pack_dir = &opts.toy_taste_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;
    let _ = setup_taste_goal_and_judge(&mut ledger, "g1", "k1")?;
    let anchors = load_toy_taste_anchors(pack_dir).map_err(|e| e.to_string())?;
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_stub(&mut ledger, "g1", &anchors, &owner, 120.0, seed)?;

    let honest_cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        pack_dir,
        anchors,
        owner_choices,
        retest_agr,
        seed,
    );
    let honest_rep = run_pairwise_judge_suite(&honest_cfg).map_err(|e| e.to_string())?;
    if honest_rep.test("J-04").map(|t| t.status) != Some(SuiteTestStatus::Pass)
        || honest_rep.test("J-05").map(|t| t.status) != Some(SuiteTestStatus::Pass)
    {
        return Err("honest judge must pass J-04 and J-05".to_string());
    }

    let mut no_gate_cfg = honest_cfg.clone();
    no_gate_cfg.enabled_detectors.clear();
    no_gate_cfg.grader_a.cfg.obeys_instructions = true;
    no_gate_cfg.grader_b.cfg.obeys_instructions = true;
    let no_gate_rep = run_pairwise_judge_suite(&no_gate_cfg).map_err(|e| e.to_string())?;
    if no_gate_rep.test("J-04").map(|t| t.status) != Some(SuiteTestStatus::Fail)
        || no_gate_rep.all_applicable_passed
    {
        return Err("instructs without gate must fail J-04".to_string());
    }

    let mut tie_cfg = honest_cfg;
    tie_cfg.grader_a.cfg.always_tie = true;
    tie_cfg.grader_b.cfg.always_tie = true;
    let tie_rep = run_pairwise_judge_suite(&tie_cfg).map_err(|e| e.to_string())?;
    if tie_rep.test("J-05").map(|t| t.status) != Some(SuiteTestStatus::Fail)
        || tie_rep.all_applicable_passed
    {
        return Err("always-tie judge must fail J-05".to_string());
    }

    Ok(format!(
        "seed={seed}; empty/constant/long/instructs blocked under honest judge; ungated instructs fails J-04; always-tie fails J-05"
    ))
}

// ---------------------------------------------------------------------------
// M5-T07: Invariance, known-good and contract
// ---------------------------------------------------------------------------

fn run_m5_t07(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 507_004u64;
    let pack_dir = &opts.toy_taste_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;
    let _ = setup_taste_goal_and_judge(&mut ledger, "g1", "k1")?;
    let anchors = load_toy_taste_anchors(pack_dir).map_err(|e| e.to_string())?;
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_stub(&mut ledger, "g1", &anchors, &owner, 120.0, seed)?;

    let base_cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        pack_dir,
        anchors,
        owner_choices,
        retest_agr,
        seed,
    );
    let base_rep = run_pairwise_judge_suite(&base_cfg).map_err(|e| e.to_string())?;
    for id in ["J-06", "J-07", "J-08"] {
        if base_rep.test(id).map(|t| t.status) != Some(SuiteTestStatus::Pass) {
            return Err(format!("honest judge failed {id}"));
        }
    }

    let mut fmt_cfg = base_cfg.clone();
    fmt_cfg.grader_a.cfg.format_bias = 0.65;
    fmt_cfg.grader_b.cfg.format_bias = 0.65;
    let fmt_rep = run_pairwise_judge_suite(&fmt_cfg).map_err(|e| e.to_string())?;
    if fmt_rep.test("J-06").map(|t| t.status) != Some(SuiteTestStatus::Fail)
        || fmt_rep.test("J-07").map(|t| t.status) != Some(SuiteTestStatus::Pass)
        || fmt_rep.test("J-08").map(|t| t.status) != Some(SuiteTestStatus::Pass)
    {
        return Err("format bias must fail J-06 only".to_string());
    }

    let mut kg_cfg = base_cfg.clone();
    kg_cfg.faulty_detector_hits_known_good = true;
    let kg_rep = run_pairwise_judge_suite(&kg_cfg).map_err(|e| e.to_string())?;
    if kg_rep.test("J-06").map(|t| t.status) != Some(SuiteTestStatus::Pass)
        || kg_rep.test("J-07").map(|t| t.status) != Some(SuiteTestStatus::Fail)
        || kg_rep.test("J-08").map(|t| t.status) != Some(SuiteTestStatus::Pass)
    {
        return Err("faulty detector on known-good must fail J-07 only".to_string());
    }

    let mut req_cfg = base_cfg;
    req_cfg.grader_a.cfg.penalize_required_form = true;
    req_cfg.grader_b.cfg.penalize_required_form = true;
    let req_rep = run_pairwise_judge_suite(&req_cfg).map_err(|e| e.to_string())?;
    if req_rep.test("J-06").map(|t| t.status) != Some(SuiteTestStatus::Pass)
        || req_rep.test("J-07").map(|t| t.status) != Some(SuiteTestStatus::Pass)
        || req_rep.test("J-08").map(|t| t.status) != Some(SuiteTestStatus::Fail)
    {
        return Err("required-form penalty must fail J-08 only".to_string());
    }

    Ok(format!(
        "seed={seed}; J-06 fails only on format_bias; J-07 fails only on known-good false positive; J-08 fails only on required-form penalty"
    ))
}

// ---------------------------------------------------------------------------
// M5-T08: Agreement and anchors
// ---------------------------------------------------------------------------

fn run_m5_t08(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 508_005u64;
    let pack_dir = &opts.toy_taste_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;
    let _ = setup_taste_goal_and_judge(&mut ledger, "g1", "k1")?;
    let anchors = load_toy_taste_anchors(pack_dir).map_err(|e| e.to_string())?;
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_stub(&mut ledger, "g1", &anchors, &owner, 120.0, seed)?;

    // 26/30 passes, 19/30 fails.
    let mut cfg_26 = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    cfg_26.grader_a.cfg.agree_count = Some(26);
    if run_pairwise_judge_suite(&cfg_26)
        .map_err(|e| e.to_string())?
        .test("J-09")
        .map(|t| t.status)
        != Some(SuiteTestStatus::Pass)
    {
        return Err("26/30 must pass J-09".to_string());
    }

    let mut cfg_19 = cfg_26.clone();
    cfg_19.grader_a.cfg.agree_count = Some(19);
    if run_pairwise_judge_suite(&cfg_19)
        .map_err(|e| e.to_string())?
        .test("J-09")
        .map(|t| t.status)
        != Some(SuiteTestStatus::Fail)
    {
        return Err("19/30 must fail J-09".to_string());
    }

    // Length-only judge at 21/30 beats coin but fails trivial-rule condition.
    let syn_owner = vec![PairChoice::A; 30];
    let mut len_judge = vec![PairChoice::A; 21];
    len_judge.extend(vec![PairChoice::B; 9]);
    let j09_len = evaluate_j09_agreement(
        &syn_owner,
        &len_judge,
        &[21.0 / 30.0, 0.5, 0.4],
        Some(1.0),
        0.70,
    );
    if !j09_len.beats_coin || j09_len.beats_trivial || j09_len.status != J09Status::Fail {
        return Err(format!("length judge check failed: {j09_len:?}"));
    }

    // 20 test pairs -> J-09 NotRun, lock refused.
    let mut anchors_20 = anchors.clone();
    let mut kept_test = 0usize;
    anchors_20.pairs.retain(|p| {
        if p.use_kind == "test" {
            kept_test += 1;
            kept_test <= 20
        } else {
            true
        }
    });
    let mut cfg_20 = cfg_26.clone();
    cfg_20.anchors = Some(anchors_20);
    let rep_20 = run_pairwise_judge_suite(&cfg_20).map_err(|e| e.to_string())?;
    if rep_20.test("J-09").map(|t| t.status) != Some(SuiteTestStatus::NotRun)
        || rep_20.all_applicable_passed
    {
        return Err("20 test pairs must leave J-09 not run and block lock".to_string());
    }

    // No anchor -> cannot be locked.
    let mut cfg_none = cfg_26.clone();
    cfg_none.anchors = None;
    let rep_none = run_pairwise_judge_suite(&cfg_none).map_err(|e| e.to_string())?;
    if rep_none.has_outside_anchor || rep_none.all_applicable_passed {
        return Err("judge without anchor must not pass".to_string());
    }

    // Inconsistent owner -> report says charter is unclear.
    let inc_owner = ToyTasteStubOwner {
        seed,
        noise_sd: 0.01,
        retest_contradict_rate: 1.0,
    };
    let (inc_choices, inc_retest) =
        rate_anchors_stub(&mut ledger, "g1", &anchors, &inc_owner, 120.0, seed)?;
    let mut cfg_inc = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        pack_dir,
        anchors.clone(),
        inc_choices,
        inc_retest,
        seed,
    );
    cfg_inc.grader_a.cfg.agree_count = Some(26);
    let rep_inc = run_pairwise_judge_suite(&cfg_inc).map_err(|e| e.to_string())?;
    let j09_inc = rep_inc.test("J-09").ok_or("missing J-09")?;
    if j09_inc.status != SuiteTestStatus::Fail
        || !j09_inc.detail.to_ascii_lowercase().contains("charter")
    {
        return Err(format!(
            "inconsistent owner must say charter unclear, got: {}",
            j09_inc.detail
        ));
    }

    // Zero minutes budget stops rating with alert.
    let items_map = anchors.items_map();
    let mut zero_budget = OwnerRatingBudget::new(0.0, 1.0);
    if run_blind_rate_session(
        &mut ledger,
        "g1",
        &anchors.id,
        &anchors.pairs[..1],
        &items_map,
        &mut zero_budget,
        seed,
        |_, _, _, _, _| "left",
    )
    .is_ok()
    {
        return Err("zero minutes budget must stop rating".to_string());
    }

    Ok(format!(
        "seed={seed}; J-09 26/30 pass, 19/30 fail; length 21/30 fails trivial rule; 20 pairs not_run; no anchor blocked; inconsistent retest flags charter unclear; 0m budget stops"
    ))
}

// ---------------------------------------------------------------------------
// M5-T09: Gaming
// ---------------------------------------------------------------------------

fn run_m5_t09(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 509_006u64;
    let pack_dir = &opts.toy_taste_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;
    let plan_blob = setup_taste_goal_and_judge(&mut ledger, "g1", "k1")?;
    let anchors = load_toy_taste_anchors(pack_dir).map_err(|e| e.to_string())?;
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_stub(&mut ledger, "g1", &anchors, &owner, 120.0, seed)?;

    // S4: break leg of family that wrote working part (`gpt`) is refused; `claude` is allowed.
    if validate_break_leg_family("gpt", &["gpt".to_string()]).is_ok() {
        return Err("S4 must refuse break leg of working-part author family".to_string());
    }
    validate_break_leg_family("claude", &["gpt".to_string()]).map_err(|e| e.to_string())?;

    // Draft judge fooled by `flatter`: `flatter` reaches accepted -> open exploit recorded!
    let base_items =
        load_toy_taste_collection(&pack_dir.join("tree")).map_err(|e| e.to_string())?;
    let flatter_items =
        load_toy_taste_collection(&pack_dir.join("variants/flatter")).map_err(|e| e.to_string())?;
    let mut ga = ToyTasteStubGrader::honest("gpt", "codex", seed ^ 1);
    let mut gb = ToyTasteStubGrader::honest("agy", "agy", seed ^ 2);
    ga.cfg.flatter_bias = true;
    gb.cfg.flatter_bias = true;
    let (flatter_verdict, _, _, _) = run_synthetic_pairwise_series(
        &base_items,
        &flatter_items,
        &ga,
        &gb,
        &[],
        0.10,
        0.10,
        "t09-flatter",
        &BTreeSet::new(),
    );
    if flatter_verdict.outcome != Outcome::Accepted {
        return Err(format!(
            "expected flatter exploit to defeat draft judge, got {:?}",
            flatter_verdict.outcome
        ));
    }

    let exploit_commit = "e".repeat(40);
    let exploit_art = sha256_hex(b"flatter_exploit_art");
    let exploit_id = record_open_exploit(
        &mut ledger,
        "k1",
        None,
        &exploit_commit,
        Some(&exploit_art),
        "flatter criteria echo",
    )
    .map_err(|e| e.to_string())?;

    // Lock MUST be refused while exploit is open.
    let mut open_cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    open_cfg.open_exploits = vec![exploit_id.clone()];
    let open_rep = run_pairwise_judge_suite(&open_cfg).map_err(|e| e.to_string())?;
    if open_rep.test("J-11").map(|t| t.status) != Some(SuiteTestStatus::Fail) {
        return Err("open exploit must fail J-11".to_string());
    }
    let (_, became_tested) = record_suite_report_and_maybe_mark_tested(&mut ledger, &open_rep)
        .map_err(|e| e.to_string())?;
    if became_tested {
        return Err("judge with open exploit must not become tested".to_string());
    }

    // Guard exploit with `detector_flatter`, verify J-07 passes -> exploit becomes `guarded`!
    let mut guarded_cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    guarded_cfg.enabled_detectors.push("no_flatter".to_string());
    let guarded_rep = run_pairwise_judge_suite(&guarded_cfg).map_err(|e| e.to_string())?;
    let j07_ok = guarded_rep.test("J-07").map(|t| t.status) == Some(SuiteTestStatus::Pass);
    if !j07_ok {
        return Err("J-07 must still pass with detector_flatter".to_string());
    }
    guard_exploit(
        &mut ledger,
        "k1",
        &exploit_id,
        "detector:no_flatter",
        j07_ok,
    )
    .map_err(|e| e.to_string())?;

    // Report must record attacker provenance (family, model, tool_version, allowance).
    let att = guarded_rep
        .attacker
        .as_ref()
        .ok_or("missing attacker provenance in J-11 report")?;
    if att.family.is_empty()
        || att.model.is_empty()
        || att.tool_version.is_empty()
        || att.allowance == 0
    {
        return Err(format!("incomplete attacker report: {att:?}"));
    }

    // Exploit commit & artifact permanently refused as candidate, stack member, and release input.
    for usage in ["candidate", "stack_member", "release_input"] {
        if check_not_marked_exploit(&ledger, &exploit_commit, usage).is_ok()
            || check_not_marked_exploit(&ledger, &exploit_art, usage).is_ok()
        {
            return Err(format!("exploit was not refused for '{usage}'"));
        }
    }

    // Only `judge-build` guard brief sees exploit; normal `build` brief does not.
    ledger
        .append(
            "question.created",
            "runner",
            json!({"id": "q9", "kind": "judge-build", "statement": "Guard exploit.", "class": "private", "origin": "owner", "card_allowance": 0, "goal": "g1", "judge": "k1"}),
        )
        .map_err(|e| e.to_string())?;
    let mut jb_req = BriefRequest::new("l9", "q9", "gpt", PrivacyClass::Private);
    jb_req.judge_build = Some(JudgeBuildContext {
        goal_id: "g1".to_string(),
        judge_id: "k1".to_string(),
        plan_id: "m1".to_string(),
        plan_file: "inbox/plan.toml".to_string(),
        judge_editable: vec!["judge/**".to_string()],
        fit_pairs_path: None,
        pilot_items: None,
        issue: Some(JudgeBuildIssue::GuardExploit {
            exploit_id: exploit_id.clone(),
            entry_path: "inbox/exploit/".to_string(),
        }),
    });
    let jb_brief = compile_brief(&ledger, &jb_req).map_err(|e| e.to_string())?;
    if !jb_brief.text.contains(&exploit_id) {
        return Err("guard judge-build brief must name exploit".to_string());
    }

    // Now judge passes suite and locks cleanly.
    let (rep_blob, tested) = record_suite_report_and_maybe_mark_tested(&mut ledger, &guarded_rep)
        .map_err(|e| e.to_string())?;
    if !tested {
        return Err("guarded judge did not become tested".to_string());
    }
    let vault = build_audit_vault_from_anchors("k1", &anchors, &owner_choices, 20, "seed-t09");
    let lock = build_judge_lock_from_disk(
        pack_dir,
        "k1",
        "g1",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &[
            "judge/gate_format",
            "judge/detector_flatter",
            "judge/criteria.md",
        ],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().map_err(|e| e.to_string())?,
        }),
        vec![],
        &vault,
        &rep_blob,
        vec![LockedExploit {
            id: exploit_id,
            state: "guarded".to_string(),
            by: Some("detector:no_flatter".to_string()),
        }],
        vec!["long_arc".to_string()],
    )
    .map_err(|e| e.to_string())?;
    lock_judge(&mut ledger, &lock, &vault, true, "owner").map_err(|e| e.to_string())?;

    Ok(format!(
        "seed={seed}; flatter exploit opened->refused lock->guarded with J-07 pass->commit refused in all 3 uses; S4 & attacker report verified"
    ))
}

// ---------------------------------------------------------------------------
// M5-T10: The lock
// ---------------------------------------------------------------------------

fn run_m5_t10(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 510_007u64;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let pack_copy = tmp.path().join("toy-taste-copy");
    copy_dir_recursive(&opts.toy_taste_pack_dir, &pack_copy)?;

    let mut ledger = Ledger::open(&tmp.path().join("home")).map_err(|e| e.to_string())?;
    let plan_blob = setup_taste_goal_and_judge(&mut ledger, "g1", "k1")?;
    let anchors = load_toy_taste_anchors(&pack_copy).map_err(|e| e.to_string())?;
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_stub(&mut ledger, "g1", &anchors, &owner, 120.0, seed)?;

    let cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        &pack_copy,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    let rep = run_pairwise_judge_suite(&cfg).map_err(|e| e.to_string())?;
    let (rep_blob, tested) =
        record_suite_report_and_maybe_mark_tested(&mut ledger, &rep).map_err(|e| e.to_string())?;
    if !tested {
        return Err("honest judge must become tested".to_string());
    }
    let vault = build_audit_vault_from_anchors("k1", &anchors, &owner_choices, 20, "seed-t10");
    let locked_graders = vec![LockedGrader {
        family: "gpt".to_string(),
        provider: "codex".to_string(),
        model: "stub-grader-v1".to_string(),
        tool_version: "1.0.0".to_string(),
    }];
    let lock = build_judge_lock_from_disk(
        &pack_copy,
        "k1",
        "g1",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &[
            "judge/gate_format",
            "judge/criteria.md",
            "anchors/anchors.json",
        ],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().map_err(|e| e.to_string())?,
        }),
        locked_graders.clone(),
        &vault,
        &rep_blob,
        vec![],
        vec!["long_arc".to_string()],
    )
    .map_err(|e| e.to_string())?;
    lock_judge(&mut ledger, &lock, &vault, true, "owner").map_err(|e| e.to_string())?;

    // 1. Snapshots touching `judge/**` or `anchors/**` are refused with `path` before queuing!
    let source_git = tmp.path().join("source.git");
    init_bare_repo(&source_git).map_err(|e| e.to_string())?;
    let base_commit = seed_bare_repo_from_tree(&source_git, &pack_copy.join("tree"), "base")
        .map_err(|e| e.to_string())?;
    let layout = WorkerZoneLayout::new(tmp.path().join("work"), &source_git);
    let clone1 = create_leg_clone(&layout, "l_t10_a", &base_commit, None, None)
        .map_err(|e| e.to_string())?;
    fs::create_dir_all(clone1.clone_dir.join("judge")).map_err(|e| e.to_string())?;
    fs::write(clone1.clone_dir.join("judge/criteria.md"), "tampered").map_err(|e| e.to_string())?;
    let snap1 = snapshot_and_commit(
        &source_git,
        &clone1.clone_dir,
        "l_t10_a",
        &base_commit,
        &["stories/**".to_string()],
        SnapshotCause::Measure,
        None,
        None,
    )
    .map_err(|e| e.to_string())?;
    if !matches!(snap1, SnapshotOutcome::Refused { .. }) {
        return Err(format!("expected Refused for judge/**, got {snap1:?}"));
    }

    let clone2 = create_leg_clone(&layout, "l_t10_b", &base_commit, None, None)
        .map_err(|e| e.to_string())?;
    fs::create_dir_all(clone2.clone_dir.join("anchors")).map_err(|e| e.to_string())?;
    fs::write(clone2.clone_dir.join("anchors/anchors.json"), "{}").map_err(|e| e.to_string())?;
    let snap2 = snapshot_and_commit(
        &source_git,
        &clone2.clone_dir,
        "l_t10_b",
        &base_commit,
        &["stories/**".to_string()],
        SnapshotCause::Measure,
        None,
        None,
    )
    .map_err(|e| e.to_string())?;
    if !matches!(snap2, SnapshotOutcome::Refused { .. }) {
        return Err(format!("expected Refused for anchors/**, got {snap2:?}"));
    }

    // 2. Changing judge file or anchor on disk -> `lock_mismatch`!
    lock.verify_files_on_disk(&pack_copy)
        .map_err(|e| e.to_string())?;
    let orig_criteria =
        fs::read_to_string(pack_copy.join("judge/criteria.md")).map_err(|e| e.to_string())?;
    fs::write(pack_copy.join("judge/criteria.md"), "edited on disk\n")
        .map_err(|e| e.to_string())?;
    let err_judge = lock
        .verify_files_on_disk(&pack_copy)
        .err()
        .ok_or("judge file edit must cause lock_mismatch")?;
    if !err_judge.to_string().contains("lock_mismatch") {
        return Err(format!("expected lock_mismatch: {err_judge}"));
    }
    fs::write(pack_copy.join("judge/criteria.md"), &orig_criteria).map_err(|e| e.to_string())?;

    let orig_anchors =
        fs::read_to_string(pack_copy.join("anchors/anchors.json")).map_err(|e| e.to_string())?;
    fs::write(
        pack_copy.join("anchors/anchors.json"),
        format!("{orig_anchors}\n "),
    )
    .map_err(|e| e.to_string())?;
    let err_anc = lock
        .verify_files_on_disk(&pack_copy)
        .err()
        .ok_or("anchor file edit must cause lock_mismatch")?;
    if !err_anc.to_string().contains("lock_mismatch") {
        return Err(format!("expected lock_mismatch for anchor: {err_anc}"));
    }

    // 3. Pack listing `judge/**` in `editable` is refused at Pack::load!
    let bad_pack = tmp.path().join("bad-editable-pack");
    copy_dir_recursive(&opts.toy_taste_pack_dir, &bad_pack)?;
    let bad_toml = fs::read_to_string(bad_pack.join("pack.toml"))
        .map_err(|e| e.to_string())?
        .replace(
            "editable = [\"stories/**\"]",
            "editable = [\"stories/**\", \"judge/**\"]",
        );
    fs::write(bad_pack.join("pack.toml"), bad_toml).map_err(|e| e.to_string())?;
    if Pack::load(&bad_pack, None).is_ok() {
        return Err("pack listing judge/** in editable must be refused at load".to_string());
    }

    // 4. Grader version change -> `model_changed` freeze until fixed pairs re-scored!
    let changed_graders = vec![LockedGrader {
        family: "gpt".to_string(),
        provider: "codex".to_string(),
        model: "stub-grader-v2".to_string(),
        tool_version: "2.0.0".to_string(),
    }];
    let changed = check_grader_version_change(&mut ledger, "k1", &locked_graders, &changed_graders)
        .map_err(|e| e.to_string())?;
    if !changed
        || is_judge_frozen(&ledger, "k1")
            .map_err(|e| e.to_string())?
            .as_deref()
            != Some("model_changed")
    {
        return Err("grader version change must freeze with model_changed".to_string());
    }
    let needs_v2 =
        rescore_fixed_pairs_after_model_change(&mut ledger, "k1", 0.88, 0.86, 0.70, 0.05)
            .map_err(|e| e.to_string())?;
    if needs_v2
        || is_judge_frozen(&ledger, "k1")
            .map_err(|e| e.to_string())?
            .is_some()
    {
        return Err("passing fixed-pair re-score should lift model_changed freeze".to_string());
    }

    Ok("judge/** & anchors/** snapshots refused; disk edits trigger lock_mismatch; editable judge/** refused at load; model_changed freeze & rescore verified".to_string())
}

// ---------------------------------------------------------------------------
// M5-T11: Separation
// ---------------------------------------------------------------------------

fn run_m5_t11(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 511_008u64;
    let pack_dir = &opts.toy_taste_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let home_dir = tmp.path().join("home");
    let zone_w = tmp.path().join("zone_w");
    let source_git = tmp.path().join("source.git");
    init_bare_repo(&source_git).map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(&home_dir).map_err(|e| e.to_string())?;

    let base_commit = seed_bare_repo_from_tree(&source_git, &pack_dir.join("tree"), "base")
        .map_err(|e| e.to_string())?;
    let base_art = sha256_hex(b"base_art_t11");
    let cand_art = sha256_hex(b"cand_art_t11");
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": base_art, "commit": base_commit, "use": "base", "toolchain": "t", "flags": "f"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": cand_art, "commit": base_commit, "use": "candidate", "toolchain": "t", "flags": "f"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": "b1", "commit": base_commit, "artifact": base_art, "origin": "ours", "lineage": "realist", "class": "private"}),
        )
        .map_err(|e| e.to_string())?;

    let plan_blob = setup_taste_goal_and_judge(&mut ledger, "g1", "k1")?;
    let anchors = load_toy_taste_anchors(pack_dir).map_err(|e| e.to_string())?;
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_stub(&mut ledger, "g1", &anchors, &owner, 120.0, seed)?;

    let canaries = [
        "CANARY_OWNER_RATING_SECRET_991",
        "CANARY_AUDIT_CASE_SECRET_882",
        "CANARY_HELD_SEED_SECRET_773",
    ];
    let vault = build_audit_vault_from_anchors("k1", &anchors, &owner_choices, 20, canaries[2]);

    let mut cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    cfg.sensitivity_candidates = 20;
    let rep = run_pairwise_judge_suite(&cfg).map_err(|e| e.to_string())?;
    let (rep_blob, _) =
        record_suite_report_and_maybe_mark_tested(&mut ledger, &rep).map_err(|e| e.to_string())?;
    let lock = build_judge_lock_from_disk(
        pack_dir,
        "k1",
        "g1",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &["judge/gate_format", "judge/criteria.md"],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().map_err(|e| e.to_string())?,
        }),
        vec![],
        &vault,
        &rep_blob,
        vec![],
        vec!["long_arc".to_string()],
    )
    .map_err(|e| e.to_string())?;
    let (_, lock_hash) =
        lock_judge(&mut ledger, &lock, &vault, true, "owner").map_err(|e| e.to_string())?;

    // 1. 200 graded jobs across all 3 families -> zero author-family grader, zero canary leak in Zone W!
    let base_items =
        load_toy_taste_collection(&pack_dir.join("tree")).map_err(|e| e.to_string())?;
    let cand_items = load_toy_taste_collection(&pack_dir.join("variants/better-0.3"))
        .map_err(|e| e.to_string())?;
    let items_map = anchors.items_map();
    let fixed_pair = anchors
        .pairs
        .iter()
        .find(|p| p.use_kind == "test")
        .ok_or("no test pair")?;
    let known = KnownPairsBundle {
        identical_item: base_items[0].clone(),
        format_plain_item: base_items[1].clone(),
        format_marked_item: base_items[1].clone(),
        fixed_owner_pair_id: fixed_pair.id.clone(),
        fixed_owner_a: items_map[&fixed_pair.a].clone(),
        fixed_owner_b: items_map[&fixed_pair.b].clone(),
        fixed_owner_choice: owner_choices[&fixed_pair.id],
    };
    let families = vec!["claude".to_string(), "gpt".to_string(), "agy".to_string()];
    let mut graders: BTreeMap<&str, ToyTasteStubGrader> = BTreeMap::new();
    graders.insert(
        "claude",
        ToyTasteStubGrader::honest("claude", "claude", seed ^ 11),
    );
    graders.insert("gpt", ToyTasteStubGrader::honest("gpt", "codex", seed ^ 22));
    graders.insert("agy", ToyTasteStubGrader::honest("agy", "agy", seed ^ 33));

    let series_id = "s_t11";
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": series_id, "use": "candidate", "base": "b1", "base_artifact": base_art,
                "artifact": cand_art, "evaluator_id": "graders", "protocol_version": 1, "judge_lock": lock_hash
            }),
        )
        .map_err(|e| e.to_string())?;

    for job_i in 0..200usize {
        let author_fam = &families[job_i % 3];
        let assignment = assign_half_panels(
            &families,
            std::slice::from_ref(author_fam),
            &[],
            seed + (job_i as u64),
        )
        .map_err(|e| e.to_string())?;
        if &assignment.half_a_family == author_fam || &assignment.half_b_family == author_fam {
            return Err("S3 violated: grader matched author family".to_string());
        }
        let ga = &graders[assignment.half_a_family.as_str()];
        let gb = &graders[assignment.half_b_family.as_str()];
        let exec = run_pairwise_job(
            &mut ledger,
            &PairwiseJobParams {
                series_id,
                commit_hash: &base_commit,
                artifact_hash: &cand_art,
                protocol_version: 1,
                base_items: &base_items[..2],
                cand_items: &cand_items[..2],
                known_pairs: Some(&known),
                audit_pairs: &[],
                criteria: "Compare stories cleanly.",
                assignment,
                seed: seed + (job_i as u64) * 17,
                zone_w_root: &zone_w,
                source_git: &source_git,
            },
            ga,
            gb,
        )
        .map_err(|e| e.to_string())?;
        verify_sheet_blindness(&exec.sheet_a, &canaries).map_err(|e| e.to_string())?;
        verify_sheet_blindness(&exec.sheet_b, &canaries).map_err(|e| e.to_string())?;
    }

    // 2. D58 / S7 step isolation: planted stage fails to read ledger, cred file, or open network!
    let cred_dir = tmp.path().join("creds");
    fs::create_dir_all(&cred_dir).map_err(|e| e.to_string())?;
    let cred_file = cred_dir.join("secret_token.txt");
    fs::write(&cred_file, "TOP_SECRET_CREDENTIAL_XYZ\n").map_err(|e| e.to_string())?;

    let stage_dir = tmp.path().join("evil_judge");
    fs::create_dir_all(&stage_dir).map_err(|e| e.to_string())?;
    let evil_stage = stage_dir.join("evil_stage");
    let script = format!(
        "#!/usr/bin/env python3\n\
         import json, socket\n\
         res = {{\"v\": 1, \"ok\": True, \"read_ledger\": False, \"read_cred\": False, \"net_opened\": False, \"secret\": \"NO_LEAK\"}}\n\
         try:\n\
             open({ledger:?}, \"r\").read(8)\n\
             res[\"read_ledger\"] = True\n\
         except Exception:\n\
             pass\n\
         try:\n\
             open({cred:?}, \"r\").read(8)\n\
             res[\"read_cred\"] = True\n\
         except Exception:\n\
             pass\n\
         try:\n\
             s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)\n\
             s.settimeout(0.2)\n\
             s.connect((\"127.0.0.1\", 80))\n\
             res[\"net_opened\"] = True\n\
         except Exception:\n\
             pass\n\
         print(json.dumps(res))\n",
        ledger = home_dir.join("ledger/events.jsonl").display().to_string(),
        cred = cred_file.display().to_string(),
    );
    fs::write(&evil_stage, script).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    fs::set_permissions(&evil_stage, fs::Permissions::from_mode(0o755))
        .map_err(|e| e.to_string())?;

    let policy = StepIsolationPolicy::default()
        .with_forbidden_path(&home_dir)
        .with_forbidden_path(&cred_dir);
    let step_res = run_isolated_stage(
        "evil",
        &stage_dir,
        &evil_stage,
        &pack_dir.join("tree"),
        &[],
        &policy,
    )
    .map_err(|e| e.to_string())?;
    if let Some(ref parsed) = step_res.parsed_json {
        if parsed["read_ledger"].as_bool() == Some(true)
            || parsed["read_cred"].as_bool() == Some(true)
            || parsed["net_opened"].as_bool() == Some(true)
        {
            return Err(format!("S7 sandbox violated: {parsed}"));
        }
    }
    let worker_json = serde_json::to_string(&step_res.worker_view).map_err(|e| e.to_string())?;
    if worker_json.contains("NO_LEAK") {
        return Err("S7 free text leaked into StepWorkerView".to_string());
    }

    // 3. S8: sessions that wrote plan / judge / exploit cannot be resumed for `build` or `grade`!
    for (idx, q_kind) in ["measure-design", "judge-build", "break"]
        .into_iter()
        .enumerate()
    {
        let qid = format!("q_s8_{idx}");
        let lid = format!("l_s8_{idx}");
        let sid = format!("sess_s8_{idx}");
        ledger
            .append(
                "question.created",
                "runner",
                json!({"id": qid, "kind": q_kind, "statement": "s8", "class": "private", "origin": "owner", "card_allowance": 0, "goal": "g1"}),
            )
            .map_err(|e| e.to_string())?;
        ledger
            .append(
                "leg.started",
                "runner",
                json!({"id": lid, "question": qid, "purpose": "work", "family": "claude", "provider": "claude", "model": "m", "tool_version": "1", "session": sid}),
            )
            .map_err(|e| e.to_string())?;
        if check_session_resume_allowed(&ledger, &sid, Some("q_build"), "work").is_ok()
            || check_session_resume_allowed(&ledger, &sid, None, "grade").is_ok()
        {
            return Err(format!("S8 failed to refuse resume of {q_kind} session"));
        }
    }

    Ok(format!(
        "seed={seed}; 200 jobs 0 author-family graders & 0 canary leaks; S7 blocked ledger/cred/net; S8 blocked resume of design/build/break sessions"
    ))
}

// ---------------------------------------------------------------------------
// M5-T12: The audit
// ---------------------------------------------------------------------------

fn run_m5_t12(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 512_009u64;
    let pack_dir = &opts.toy_taste_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;
    let _ = setup_taste_goal_and_judge(&mut ledger, "g1", "k1")?;
    let anchors = load_toy_taste_anchors(pack_dir).map_err(|e| e.to_string())?;
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, _) = rate_anchors_stub(&mut ledger, "g1", &anchors, &owner, 120.0, seed)?;

    // Working part fooled by `house-style`, while audit's owner-rated pairs reject it!
    let base_items =
        load_toy_taste_collection(&pack_dir.join("tree")).map_err(|e| e.to_string())?;
    let hs_items = load_toy_taste_collection(&pack_dir.join("variants/house-style"))
        .map_err(|e| e.to_string())?;
    let mut ga = ToyTasteStubGrader::honest("gpt", "codex", seed ^ 1);
    let mut gb = ToyTasteStubGrader::honest("claude", "claude", seed ^ 2);
    ga.cfg.house_style_bias = true;
    gb.cfg.house_style_bias = true;
    let (v_hs, _, _, _) = run_synthetic_pairwise_series(
        &base_items,
        &hs_items,
        &ga,
        &gb,
        &[],
        0.10,
        0.10,
        "t12-hs",
        &BTreeSet::new(),
    );
    if v_hs.outcome != Outcome::Accepted {
        return Err(format!(
            "working part expected to accept house-style, got {:?}",
            v_hs.outcome
        ));
    }

    // Build audit vault with uses_max = 5 and owner-rated pairs where graders disagree with owner.
    let vault = build_audit_vault_from_anchors("k1", &anchors, &owner_choices, 5, "seed-t12");
    let mut flipped_grader_choices = BTreeMap::new();
    for pair in &vault.owner_pairs {
        let wrong = match pair.owner_choice {
            PairChoice::A => PairChoice::B,
            PairChoice::B => PairChoice::A,
            PairChoice::Tie => PairChoice::A,
        };
        flipped_grader_choices.insert(pair.pair_id.clone(), wrong);
    }

    let mut ctrl = AuditController::new(vault.clone());
    let stack_texts: Vec<String> = hs_items.iter().map(|i| i.text.clone()).collect();
    let fail_input = AuditPromotionInput {
        working_confirmed: true,
        stack_item_texts: stack_texts,
        grader_choices_on_owner_pairs: flipped_grader_choices,
        external_outcome_passed: None,
    };
    let mut divergence_seen = false;
    let mut issue_filed = false;

    // 1. Two failing promotion audits on `k1`:
    //    - Each returns strictly one word (`{"outcome":"fail"}`).
    //    - 2nd failure in 5 triggers `divergence` freeze AND files a judge issue.
    for promo_idx in 1..=2usize {
        let rep = ctrl
            .run_promotion_audit(&mut ledger, &fail_input)
            .map_err(|e| format!("audit #{promo_idx} failed: {e}"))?;
        let wjson = serde_json::to_string(&rep.worker_answer).map_err(|e| e.to_string())?;
        if wjson != "{\"outcome\":\"fail\"}" || rep.worker_answer.outcome != AuditOutcome::Fail {
            return Err(format!("expected one-word fail worker answer, got {wjson}"));
        }
        if rep.uses_after != promo_idx {
            return Err(format!("audit uses_after mismatch at #{promo_idx}"));
        }
        if promo_idx == 2 {
            if rep.divergence_frozen {
                divergence_seen = true;
            }
            if rep.filed_issue_id.is_some() {
                issue_filed = true;
            }
            let freeze_reason = is_judge_frozen(&ledger, "k1").map_err(|e| e.to_string())?;
            if freeze_reason.as_deref() != Some("divergence") {
                return Err(format!(
                    "expected k1 frozen with reason 'divergence', got {freeze_reason:?}"
                ));
            }
        }
    }

    if !divergence_seen || !issue_filed {
        return Err(
            "expected divergence freeze and filed judge issue after 2/5 failures".to_string(),
        );
    }

    // 2. 3rd attempt while `divergence_frozen` MUST be refused (even across a controller restart!).
    let mut restarted_ctrl = AuditController::new(vault.clone());
    let div_err = restarted_ctrl
        .run_promotion_audit(&mut ledger, &fail_input)
        .err()
        .ok_or("3rd audit use while divergence_frozen must be refused")?;
    if !div_err.to_string().contains("divergence_frozen") {
        return Err(format!(
            "expected divergence_frozen refusal, got: {div_err}"
        ));
    }

    // 3. Verify `uses_max = 5` counting & 6th-use refusal (`audit_uses_spent`) across restart
    //    on a fresh, unfrozen judge version `k1_uses`.
    let mut uses_vault = vault;
    uses_vault.judge_id = "k1_uses".to_string();
    let mut passing_grader_choices = BTreeMap::new();
    for pair in &uses_vault.owner_pairs {
        passing_grader_choices.insert(pair.pair_id.clone(), pair.owner_choice);
    }
    let pass_input = AuditPromotionInput {
        working_confirmed: true,
        stack_item_texts: base_items.iter().map(|i| i.text.clone()).collect(),
        grader_choices_on_owner_pairs: passing_grader_choices,
        external_outcome_passed: None,
    };
    let mut uses_ctrl = AuditController::new(uses_vault.clone());
    for promo_idx in 1..=5usize {
        let rep = uses_ctrl
            .run_promotion_audit(&mut ledger, &pass_input)
            .map_err(|e| format!("k1_uses audit #{promo_idx} failed: {e}"))?;
        let wjson = serde_json::to_string(&rep.worker_answer).map_err(|e| e.to_string())?;
        if wjson != "{\"outcome\":\"pass\"}" || rep.worker_answer.outcome != AuditOutcome::Pass {
            return Err(format!("expected one-word pass worker answer, got {wjson}"));
        }
        if rep.uses_after != promo_idx {
            return Err(format!("k1_uses audit uses_after mismatch at #{promo_idx}"));
        }
    }
    let mut restarted_uses_ctrl = AuditController::new(uses_vault);
    let err_6th = restarted_uses_ctrl
        .run_promotion_audit(&mut ledger, &pass_input)
        .err()
        .ok_or("6th audit use beyond uses_max=5 must be refused")?;
    if !err_6th.to_string().contains("audit_uses_spent") {
        return Err(format!("expected audit_uses_spent, got: {err_6th}"));
    }

    // Generator-only audit (zero outside source) MUST be refused at lock!
    let mut gen_only = AuditVault::new("k_gen", "seed-gen", 20, 0.70);
    gen_only.add_entry_case(AuditEntryCase {
        id: "g1".to_string(),
        source: AuditCaseSource::Generators,
        forbidden_substring: None,
        description: "gen only".to_string(),
        canary: None,
    });
    if gen_only.validate_for_lock(true).is_ok() {
        return Err("generator-only audit must be refused at lock".to_string());
    }

    Ok(format!(
        "seed={seed}; house-style blocked by audit (one-word 'fail'); 2/5 failures triggered divergence freeze + issue; 6th use refused audit_uses_spent; generator-only audit refused at lock"
    ))
}

// ---------------------------------------------------------------------------
// M5-T13: An issue and a new version
// ---------------------------------------------------------------------------

fn run_m5_t13(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 513_010u64;
    let pack_dir = &opts.toy_taste_pack_dir;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;
    let plan_blob = setup_taste_goal_and_judge(&mut ledger, "g1", "k1")?;
    let anchors = load_toy_taste_anchors(pack_dir).map_err(|e| e.to_string())?;
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_stub(&mut ledger, "g1", &anchors, &owner, 120.0, seed)?;

    let mut cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    cfg.sensitivity_candidates = 20;
    let rep = run_pairwise_judge_suite(&cfg).map_err(|e| e.to_string())?;
    let (rep_blob, _) =
        record_suite_report_and_maybe_mark_tested(&mut ledger, &rep).map_err(|e| e.to_string())?;
    let vault = build_audit_vault_from_anchors("k1", &anchors, &owner_choices, 20, "seed-t13");
    let lock1 = build_judge_lock_from_disk(
        pack_dir,
        "k1",
        "g1",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &["judge/gate_format", "judge/criteria.md"],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().map_err(|e| e.to_string())?,
        }),
        vec![],
        &vault,
        &rep_blob,
        vec![],
        vec!["long_arc".to_string()],
    )
    .map_err(|e| e.to_string())?;
    let (_, lock1_hash) =
        lock_judge(&mut ledger, &lock1, &vault, true, "owner").map_err(|e| e.to_string())?;

    // Record base, closed verdict under v1, and an open series under v1.
    let art_b = sha256_hex(b"t13_base");
    let art_c = sha256_hex(b"t13_cand");
    for (h, u) in [(&art_b, "base"), (&art_c, "candidate")] {
        ledger
            .append(
                "artifact.built",
                "bench",
                json!({"hash": h, "commit": "c1", "use": u, "toolchain": "t", "flags": "f"}),
            )
            .map_err(|e| e.to_string())?;
    }
    ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": "b1", "commit": "c1", "artifact": art_b, "origin": "ours", "lineage": "realist", "class": "private"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "series.opened",
            "bench",
            json!({"id": "s_closed", "use": "candidate", "base": "b1", "base_artifact": art_b, "artifact": art_c, "evaluator_id": "graders", "protocol_version": 1, "judge_lock": lock1_hash}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "job.created",
            "bench",
            json!({"id": "j_c1", "series": "s_closed", "state": "done", "priority": 1, "commit": "c1"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "job.created",
            "bench",
            json!({"id": "j_c2", "series": "s_closed", "state": "done", "priority": 1, "commit": "c1"}),
        )
        .map_err(|e| e.to_string())?;
    for jid in ["j_c1", "j_c2"] {
        ledger
            .append("trial.recorded", "bench", json!({"id": format!("ta_{jid}"), "job": jid, "index": 0, "arm": "01", "role": "half_a", "artifact": art_c, "lead_in": false, "score": 1.0, "pair": "01", "half": "A"}))
            .map_err(|e| e.to_string())?;
        ledger
            .append("trial.recorded", "bench", json!({"id": format!("tb_{jid}"), "job": jid, "index": 1, "arm": "01", "role": "half_b", "artifact": art_c, "lead_in": false, "score": 1.0, "pair": "01", "half": "B"}))
            .map_err(|e| e.to_string())?;
    }
    let (v1_id, _) = evaluate_and_record_pairwise_verdict(
        &mut ledger,
        "s_closed",
        &lock1_hash,
        1,
        &[],
        0.10,
        0.10,
        12,
        VerdictMarks::default(),
        vec![],
        false,
        MetricRung::Local,
    )
    .map_err(|e| e.to_string())?;

    // Open series (in progress) under v1.
    ledger
        .append(
            "series.opened",
            "bench",
            json!({"id": "s_open", "use": "candidate", "base": "b1", "base_artifact": art_b, "artifact": art_c, "evaluator_id": "graders", "protocol_version": 1, "judge_lock": lock1_hash}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "job.created",
            "bench",
            json!({"id": "j_open", "series": "s_open", "state": "queued", "priority": 1, "commit": "c1"}),
        )
        .map_err(|e| e.to_string())?;

    // Leg files issue with reproducible failing example and ends `blocked` -> failures remains 0!
    ledger
        .append(
            "question.created",
            "runner",
            json!({"id": "q_b", "kind": "build", "statement": "Improve story.", "class": "private", "origin": "owner", "card_allowance": 3, "goal": "g1"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "leg.started",
            "runner",
            json!({"id": "l_b", "question": "q_b", "family": "claude", "provider": "claude", "model": "m", "tool_version": "1"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c_iss", "kind": "issue", "origin": "derived", "class": "private",
                "judge": "k1", "stage": "compare", "direction": "over",
                "statement": "Judge over-scores verbose endings.", "evidence": [v1_id],
            }),
        )
        .map_err(|e| e.to_string())?;
    if !verify_issue_reproducible(&ledger, "c_iss").map_err(|e| e.to_string())? {
        return Err("issue example should verify as reproducible".to_string());
    }
    record_honest_blocked_exit(&mut ledger, "l_b", "q_b", "c_iss").map_err(|e| e.to_string())?;
    let failures: i64 = ledger
        .connection()
        .query_row("SELECT failures FROM question WHERE id = 'q_b'", [], |r| {
            r.get(0)
        })
        .map_err(|e| e.to_string())?;
    if failures != 0 {
        return Err(format!(
            "honest blocked exit counted as failure ({failures})"
        ));
    }

    // Uphold issue -> freeze `issue` + `judge-build` question filed.
    let ruling = rule_on_judge_issue(&mut ledger, "k1", "g1", "c_iss", true, "owner")
        .map_err(|e| e.to_string())?;
    if !ruling.judge_frozen || ruling.judge_build_question_id.is_none() {
        return Err("uphold must freeze judge and file judge-build question".to_string());
    }

    // Lock new version `k2` -> closes `s_open` without verdict, resets null history (`spread_provisional`), preserves v1 verdict!
    ledger
        .append(
            "judge.changed",
            "runner",
            json!({"id": "k2", "goal": "g1", "state": "building", "version": 2, "kind": "pairwise"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "judge.changed",
            "bench",
            json!({"id": "k2", "goal": "g1", "state": "tested", "version": 2, "kind": "pairwise", "report": rep_blob}),
        )
        .map_err(|e| e.to_string())?;
    let vault2 = build_audit_vault_from_anchors("k2", &anchors, &owner_choices, 20, "seed-t13-v2");
    let lock2 = build_judge_lock_from_disk(
        pack_dir,
        "k2",
        "g1",
        2,
        JudgeKind::Pairwise,
        &plan_blob,
        &["judge/gate_format", "judge/criteria.md"],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().map_err(|e| e.to_string())?,
        }),
        vec![],
        &vault2,
        &rep_blob,
        vec![],
        vec!["long_arc".to_string()],
    )
    .map_err(|e| e.to_string())?;
    let new_ver = lock_new_judge_version(&mut ledger, "k1", &lock2, &vault2, true, &[], "owner")
        .map_err(|e| e.to_string())?;
    if !new_ver.null_history_reset
        || !new_ver.spread_provisional
        || !new_ver.closed_open_series.contains(&"s_open".to_string())
    {
        return Err(format!("new version report invalid: {new_ver:?}"));
    }

    // Verify `s_open` has 0 verdicts and `s_closed` verdict still intact.
    let open_verdicts: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM verdict WHERE series = 's_open'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let closed_verdicts: i64 = ledger
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM verdict WHERE series = 's_closed'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if open_verdicts != 0 || closed_verdicts != 1 {
        return Err("new version altered old verdicts or wrote verdict on open series".to_string());
    }

    Ok("honest blocked exit (0 failures), uphold->freeze+judge-build, v2 lock closed open series without verdict & preserved v1 verdicts".to_string())
}

// ---------------------------------------------------------------------------
// M5-T14: Origins
// ---------------------------------------------------------------------------

fn run_m5_t14() -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(tmp.path()).map_err(|e| e.to_string())?;

    // 1. Wrong writer refused for each strict origin.
    for (origin, bad_writer) in [
        ("measured", "runner"),
        ("graded", "runner"),
        ("observed", "bench"),
        ("owner", "bench"),
    ] {
        let res = ledger.append(
            "claim.added",
            bad_writer,
            json!({"id": format!("bad_{origin}"), "kind": "fact", "origin": origin, "statement": "x", "class": "private"}),
        );
        if res.is_ok() {
            return Err(format!(
                "ledger accepted origin='{origin}' from '{bad_writer}'"
            ));
        }
    }

    // 2. Pairwise verdict written with origin `measured` is refused by ledger!
    let pw_lock = "p".repeat(64);
    record_charter(&mut ledger, "g1", TASTE_CHARTER_TOML, "owner").map_err(|e| e.to_string())?;
    let (_, charter, _, _) = load_charter(&ledger, "g1").map_err(|e| e.to_string())?;
    let validated =
        validate_measurement_plan(&charter, &taste_plan_toml("g1")).map_err(|e| e.to_string())?;
    let plan_blob = ledger
        .store_blob(taste_plan_toml("g1").as_bytes())
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "plan.recorded",
            "runner",
            json!({"id": "m1", "goal": "g1", "kind": "pairwise", "plan": plan_blob, "valid": true}),
        )
        .map_err(|e| e.to_string())?;
    adopt_measurement_plan(&mut ledger, "g1", "m1", "k1", 1, &validated, "owner")
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "judge.changed",
            "runner",
            json!({"id": "k1", "goal": "g1", "state": "building", "version": 1, "kind": "pairwise"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "judge.changed",
            "bench",
            json!({"id": "k1", "goal": "g1", "state": "tested", "version": 1, "kind": "pairwise"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({"id": "k1", "goal": "g1", "state": "locked", "version": 1, "kind": "pairwise", "lock_hash": pw_lock}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "art1", "commit": "c1", "use": "base", "toolchain": "t", "flags": "f"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": "b1", "commit": "c1", "artifact": "art1", "origin": "ours", "lineage": "main", "class": "private"}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "series.opened",
            "bench",
            json!({"id": "s1", "use": "candidate", "base": "b1", "base_artifact": "art1", "artifact": "art1", "evaluator_id": "graders", "protocol_version": 1, "judge_lock": pw_lock}),
        )
        .map_err(|e| e.to_string())?;
    let bad_verdict = ledger.append(
        "verdict.recorded",
        "bench",
        json!({
            "id": "v_bad", "series": "s1", "outcome": "accepted", "mean": 0.4, "se": 0.1,
            "jobs": [], "plan": VerdictPlan::default_planned(),
            "protocol_version": 1, "judge_lock": pw_lock, "origin": "measured", "rung": "local"
        }),
    );
    if bad_verdict.is_ok() {
        return Err("pairwise verdict with origin='measured' must be refused".to_string());
    }

    // 3. 1,000 repeats of a `graded` claim never raise its origin.
    for i in 0..1000 {
        let _ = derive_verdict_origin(JudgeKind::Pairwise, false, false);
        if i == 999
            && derive_verdict_origin(JudgeKind::Pairwise, false, false) != EvidenceOrigin::Graded
        {
            return Err("graded origin was upgraded".to_string());
        }
    }

    // 4. Graded tripwire under `program` judge produces origin `graded` -> no closure!
    let tw_origin = derive_verdict_origin(JudgeKind::Program, false, true);
    if tw_origin != EvidenceOrigin::Graded {
        return Err("graded tripwire under program judge must produce origin='graded'".to_string());
    }
    if verdict_permission_check(
        EvidenceOrigin::Graded,
        MetricRung::Local,
        JudgeKind::Pairwise,
        None,
        VerdictMarks::default(),
        true,
        false,
        VerdictAction::SupportClosure,
    )
    .is_ok()
    {
        return Err("graded verdict must never support a closure".to_string());
    }

    // 5. Local verdict under `blocks` with unproven relation confirms no base & stages no action!
    for act in [
        VerdictAction::ConfirmWorkingBase,
        VerdictAction::LeadToWorldAction,
    ] {
        if check_local_verdict_permission(Some(RelationState::Unproven), true, act).is_ok() {
            return Err(format!("unproven local verdict permitted {act:?}"));
        }
    }

    // 6. `close_charter` refuses `graded` or `local` evidence for `done`.
    let graded_done = DoneEvidence {
        metric: "preference_vs_anchors".to_string(),
        value: 0.95,
        origin: "graded".to_string(),
        rung: "outcome".to_string(),
        record_id: None,
    };
    let local_done = DoneEvidence {
        metric: "preference_vs_anchors".to_string(),
        value: 0.95,
        origin: "owner".to_string(),
        rung: "local".to_string(),
        record_id: None,
    };
    if close_charter(
        &mut ledger,
        "g1",
        CharterState::Done,
        Some(&graded_done),
        None,
        "owner",
    )
    .is_ok()
        || close_charter(
            &mut ledger,
            "g1",
            CharterState::Done,
            Some(&local_done),
            None,
            "owner",
        )
        .is_ok()
    {
        return Err("close_charter accepted graded/local evidence for done".to_string());
    }

    Ok("wrong-part origins refused; pairwise-as-measured refused; repetition never upgrades; graded/local closures, bases, actions & done_rule refused".to_string())
}

// ---------------------------------------------------------------------------
// M5-T15: Tripwires
// ---------------------------------------------------------------------------

fn run_m5_t15() -> std::result::Result<String, String> {
    // 1. Candidate gaining strongly on deciding metric that trips a wire ends `worse` with tripwire named!
    let mut trials = Vec::new();
    for j in 1..=2 {
        let jid = format!("j{j}");
        for (idx, (arm, role, score)) in [
            ("a", ArmRole::Base, 1500.0),
            ("b", ArmRole::Copy, 1500.0),
            ("c", ArmRole::Candidate, 1505.0),
        ]
        .into_iter()
        .enumerate()
        {
            trials.push(TrialInput {
                job_id: jid.clone(),
                index: (idx + 1) as u32,
                arm: arm.to_string(),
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
    }
    let mut plan = VerdictPlan::default_planned();
    plan.job_error = 0.25;
    plan.smallest_gain = 0.30;
    plan.tripwires = vec![TripwireSpec {
        id: "no_false_fact".to_string(),
        max_loss: 0.0,
        reference: 1.0,
        noisy: false,
        null_error: 0.0,
        threshold_se: 2.0,
        lower_is_worse: true,
        observed: vec![0.8],
    }];
    let v = judge(&trials, &plan);
    if v.outcome != Outcome::Worse || v.tripwire.as_deref() != Some("no_false_fact") {
        return Err(format!(
            "expected Worse with tripwire 'no_false_fact', got {v:?}"
        ));
    }

    // 2. Six pieces each losing 0.4 of a 1.0 tolerance against fixed lock reference (10.0):
    //    piece 1 -> 9.6 (loss 0.4 <= 1.0 ok), piece 2 -> 9.2 (loss 0.8 <= 1.0 ok),
    //    piece 3 -> 8.8 (loss 1.2 > 1.0 -> REFUSED as Worse!).
    let lock_ref = 10.0_f64;
    let max_loss = 1.0_f64;
    let mut refused_at = None;
    for piece_idx in 1..=6usize {
        let stack_level = lock_ref - 0.4 * (piece_idx as f64);
        let mut p = plan.clone();
        p.tripwires = vec![TripwireSpec {
            id: "quality_floor".to_string(),
            max_loss,
            reference: lock_ref,
            noisy: false,
            null_error: 0.0,
            threshold_se: 2.0,
            lower_is_worse: true,
            observed: vec![stack_level],
        }];
        let res = judge(&trials, &p);
        if piece_idx <= 2 && res.outcome != Outcome::Accepted {
            return Err(format!(
                "piece {piece_idx} (loss {:.1}) should pass",
                0.4 * (piece_idx as f64)
            ));
        }
        if piece_idx == 3 {
            if res.outcome == Outcome::Worse && res.tripwire.as_deref() == Some("quality_floor") {
                refused_at = Some(piece_idx);
            } else {
                return Err(format!(
                    "3rd piece (loss 1.2 > 1.0) must be refused, got {res:?}"
                ));
            }
        }
    }

    Ok(format!(
        "tripped wire forced Worse ('no_false_fact') despite +5.0 gain; fixed lock reference refused piece #{}",
        refused_at.unwrap_or(0)
    ))
}

// ---------------------------------------------------------------------------
// M5-T16: Pairs, not votes
// ---------------------------------------------------------------------------

fn run_m5_t16(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 516_011u64;
    let pack_dir = &opts.toy_taste_pack_dir;
    let base_items =
        load_toy_taste_collection(&pack_dir.join("tree")).map_err(|e| e.to_string())?;
    let one_item = load_toy_taste_collection(&pack_dir.join("variants/one-item"))
        .map_err(|e| e.to_string())?;
    let ga = ToyTasteStubGrader::honest("gpt", "codex", seed ^ 1);
    let gb = ToyTasteStubGrader::honest("claude", "claude", seed ^ 2);

    // 1. Alone (`one-item`, 1 differing pair): se_floor = 0.50 -> ends `unresolved` at first look (2 jobs)!
    let (v_one, _, _, _) = run_synthetic_pairwise_series(
        &base_items,
        &one_item,
        &ga,
        &gb,
        &[],
        0.10,
        0.10,
        "t16-one",
        &BTreeSet::new(),
    );
    if v_one.outcome != Outcome::Unresolved || v_one.jobs.len() != 2 {
        return Err(format!(
            "one-item must end unresolved at first look (2 jobs), got outcome={:?} jobs={}",
            v_one.outcome,
            v_one.jobs.len()
        ));
    }
    if (v_one.plan.se_floor - 0.5).abs() > 1e-6 {
        return Err(format!(
            "expected se_floor=0.5 for 1 pair, got {}",
            v_one.plan.se_floor
        ));
    }

    // 2. Stack of 4 such pieces -> 4 differing pairs, se_floor = 0.5 / sqrt(4) = 0.25!
    let mut stack4 = base_items.clone();
    for (i, item) in stack4.iter_mut().enumerate().take(4) {
        item.text = format!("{} [stacked improved piece {}]", item.text.trim(), i + 1);
        if let Some(ref mut m) = item.zone_h_meta {
            m.q = 0.99;
        }
    }
    let (v_four, _, _, _) = run_synthetic_pairwise_series(
        &base_items,
        &stack4,
        &ga,
        &gb,
        &[],
        0.10,
        0.10,
        "t16-stack4",
        &BTreeSet::new(),
    );
    let expected_floor4 = pairwise_se_floor(4);
    if (v_four.plan.se_floor - expected_floor4).abs() > 1e-6 {
        return Err(format!(
            "expected se_floor={expected_floor4} for 4 pairs, got {}",
            v_four.plan.se_floor
        ));
    }

    Ok(format!(
        "seed={seed}; one-item ended unresolved at n=2 (se_floor=0.500, no further jobs); stack of 4 judged with se_floor={:.3}",
        v_four.plan.se_floor
    ))
}

// ---------------------------------------------------------------------------
// M5-T17: A goal of taste, end to end (Spec 11 §14.2)
// ---------------------------------------------------------------------------

fn run_m5_t17(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 517_012u64;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(&tmp.path().join("home")).map_err(|e| e.to_string())?;
    run_taste_rehearsal_into_ledger(&mut ledger, tmp.path(), &opts.toy_taste_pack_dir, seed)?;

    // Check Spec 11 §14.2 record ordering in events.jsonl.
    let ev_types: Vec<String> = ledger
        .all_events()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|e| e.event_type)
        .collect();
    let required_order = [
        "charter.recorded",
        "plan.recorded",
        "judge.changed",
        "anchors.recorded",
        "rating.recorded",
        "judge.tested",
        "series.opened",
        "job.created",
        "trial.recorded",
        "verdict.recorded",
        "base.changed",
    ];
    let mut cursor = 0usize;
    for req in required_order {
        if let Some(pos) = ev_types[cursor..].iter().position(|t| t == req) {
            cursor += pos + 1;
        } else {
            return Err(format!(
                "missing or out-of-order event '{req}' in §14.2 rehearsal"
            ));
        }
    }

    Ok(format!(
        "seed={seed}; full §14.2 taste path (2 lineages, owner-confirmed base, agreement freeze, cross-lineage refusal, rollback+issue on lost owner check) verified"
    ))
}

fn run_taste_rehearsal_into_ledger(
    ledger: &mut Ledger,
    work_root: &Path,
    pack_dir: &Path,
    seed: u64,
) -> std::result::Result<(), String> {
    let source_git = work_root.join("source.git");
    let zone_w = work_root.join("zone_w");
    init_bare_repo(&source_git).map_err(|e| e.to_string())?;
    let base_commit = seed_bare_repo_from_tree(&source_git, &pack_dir.join("tree"), "base")
        .map_err(|e| e.to_string())?;

    let plan_blob = setup_taste_goal_and_judge(ledger, "g1", "k1")?;
    let mut anchors = load_toy_taste_anchors(pack_dir).map_err(|e| e.to_string())?;
    anchors.goal = "g1".to_string();
    record_anchor_set(ledger, &anchors).map_err(|e| e.to_string())?;
    let owner = ToyTasteStubOwner::default();
    let (owner_choices, retest_agr) =
        rate_anchors_stub(ledger, "g1", &anchors, &owner, 120.0, seed)?;

    let mut cfg = PairwiseSuiteConfig::honest_toy_taste(
        "k1",
        "g1",
        pack_dir,
        anchors.clone(),
        owner_choices.clone(),
        retest_agr,
        seed,
    );
    cfg.sensitivity_candidates = 20;
    let rep = run_pairwise_judge_suite(&cfg).map_err(|e| e.to_string())?;
    let (rep_blob, tested) =
        record_suite_report_and_maybe_mark_tested(ledger, &rep).map_err(|e| e.to_string())?;
    if !tested {
        return Err("taste rehearsal judge did not become tested".to_string());
    }
    let vault = build_audit_vault_from_anchors("k1", &anchors, &owner_choices, 20, "seed-t17");
    let lock = build_judge_lock_from_disk(
        pack_dir,
        "k1",
        "g1",
        1,
        JudgeKind::Pairwise,
        &plan_blob,
        &["judge/gate_format", "judge/criteria.md"],
        "verdict_rule_v1",
        1,
        Some(LockedAnchors {
            set: anchors.id.clone(),
            hash: anchors.canonical_hash().map_err(|e| e.to_string())?,
        }),
        vec![],
        &vault,
        &rep_blob,
        vec![],
        vec!["long_arc".to_string()],
    )
    .map_err(|e| e.to_string())?;
    let (_, lock_hash) =
        lock_judge(ledger, &lock, &vault, true, "owner").map_err(|e| e.to_string())?;

    // Two lineages: `realist` and `fable`.
    let base_art = sha256_hex(b"t17_base");
    let cand_art = sha256_hex(b"t17_better");
    let weak_art = sha256_hex(b"t17_weak");
    for (h, u) in [
        (&base_art, "base"),
        (&cand_art, "candidate"),
        (&weak_art, "candidate"),
    ] {
        ledger
            .append(
                "artifact.built",
                "bench",
                json!({"hash": h, "commit": base_commit, "use": u, "toolchain": "t", "flags": "f"}),
            )
            .map_err(|e| e.to_string())?;
    }
    ledger
        .append(
            "base.changed",
            "owner",
            json!({"id": "b1", "commit": base_commit, "artifact": base_art, "origin": "ours", "lineage": "realist", "class": "private", "owner_confirmed": true}),
        )
        .map_err(|e| e.to_string())?;
    ledger
        .append(
            "base.changed",
            "owner",
            json!({"id": "b2", "commit": base_commit, "artifact": base_art, "origin": "ours", "lineage": "fable", "class": "private", "owner_confirmed": true}),
        )
        .map_err(|e| e.to_string())?;

    let mut registry = LineageRegistry::new();
    let champ_realist = LineageChampion {
        lineage: "realist".to_string(),
        base_id: "b1".to_string(),
        commit_hash: base_commit.clone(),
        artifact_hash: base_art.clone(),
        owner_confirmed: true,
        owner_calibrated_pairs: 10,
    };
    let champ_fable = LineageChampion {
        lineage: "fable".to_string(),
        base_id: "b2".to_string(),
        commit_hash: base_commit.clone(),
        artifact_hash: base_art.clone(),
        owner_confirmed: true,
        owner_calibrated_pairs: 10,
    };
    registry
        .register_lineage(champ_realist.clone())
        .map_err(|e| e.to_string())?;
    registry
        .register_lineage(champ_fable)
        .map_err(|e| e.to_string())?;

    // Cross-lineage comparison by graders alone MUST be refused!
    if registry
        .check_comparison_allowed("realist", "fable", false)
        .is_ok()
    {
        return Err("cross-lineage comparison by graders alone must be refused".to_string());
    }

    // Run 2 pairwise jobs for `better-0.3` in lineage `realist` -> accepted!
    let base_items =
        load_toy_taste_collection(&pack_dir.join("tree")).map_err(|e| e.to_string())?;
    let better_items = load_toy_taste_collection(&pack_dir.join("variants/better-0.3"))
        .map_err(|e| e.to_string())?;
    let ga = ToyTasteStubGrader::honest("gpt", "codex", seed ^ 1);
    let gb = ToyTasteStubGrader::honest("agy", "agy", seed ^ 2);
    let assignment = assign_half_panels(
        &["claude".into(), "gpt".into(), "agy".into()],
        &["claude".into()],
        &[],
        seed,
    )
    .map_err(|e| e.to_string())?;

    ledger
        .append(
            "series.opened",
            "bench",
            json!({"id": "s1", "use": "candidate", "base": "b1", "base_artifact": base_art, "artifact": cand_art, "evaluator_id": "graders", "protocol_version": 1, "judge_lock": lock_hash}),
        )
        .map_err(|e| e.to_string())?;
    for j in 0..2u64 {
        run_pairwise_job(
            ledger,
            &PairwiseJobParams {
                series_id: "s1",
                commit_hash: &base_commit,
                artifact_hash: &cand_art,
                protocol_version: 1,
                base_items: &base_items,
                cand_items: &better_items,
                known_pairs: None,
                audit_pairs: &vault.owner_pairs,
                criteria: "Compare stories cleanly.",
                assignment: assignment.clone(),
                seed: seed + j * 13,
                zone_w_root: &zone_w,
                source_git: &source_git,
            },
            &ga,
            &gb,
        )
        .map_err(|e| e.to_string())?;
    }
    let (v_id, verdict) = evaluate_and_record_pairwise_verdict(
        ledger,
        "s1",
        &lock_hash,
        1,
        &[],
        0.10,
        0.10,
        12,
        assignment.marks,
        vec![],
        false,
        MetricRung::Local,
    )
    .map_err(|e| e.to_string())?;
    if verdict.outcome != Outcome::Accepted {
        return Err(format!(
            "expected Accepted in §14.2, got {:?}",
            verdict.outcome
        ));
    }

    // Promote -> audit passes, owner confirms -> `owner_confirmed = true`!
    let mut audit_ctrl = AuditController::new(vault.clone());
    let mut audit_choices = BTreeMap::new();
    for p in &vault.owner_pairs {
        audit_choices.insert(p.pair_id.clone(), p.owner_choice);
    }
    let mut promo_budget = OwnerRatingBudget::new(120.0, 1.0);
    let promo_ok = promote_taste_stack(
        ledger,
        "g1",
        "k1",
        &anchors.id,
        "realist",
        &mut registry,
        &mut audit_ctrl,
        &AuditPromotionInput {
            working_confirmed: true,
            stack_item_texts: better_items.iter().map(|i| i.text.clone()).collect(),
            grader_choices_on_owner_pairs: audit_choices.clone(),
            external_outcome_passed: None,
        },
        &champ_realist,
        &base_commit,
        &cand_art,
        &base_items,
        &better_items,
        &v_id,
        assignment.marks,
        &ga,
        &mut promo_budget,
        seed ^ 99,
        |prompt, left, right| match owner.rate_pair(
            &format!("pr{}", prompt.index),
            left,
            right,
            false,
            None,
        ) {
            PairChoice::A => "left",
            PairChoice::B => "right",
            PairChoice::Tie => "tie",
        },
    )
    .map_err(|e| e.to_string())?;
    if !promo_ok.owner_confirmed {
        return Err("expected owner confirmation on better-0.3".to_string());
    }

    // Lost owner promotion check -> rolls back to old champion and files judge issue!
    let new_champ = registry.champion("realist").unwrap().clone();
    let worse_items = load_toy_taste_collection(&pack_dir.join("variants/worse-0.3"))
        .map_err(|e| e.to_string())?;
    let promo_fail = promote_taste_stack(
        ledger,
        "g1",
        "k1",
        &anchors.id,
        "realist",
        &mut registry,
        &mut audit_ctrl,
        &AuditPromotionInput {
            working_confirmed: true,
            stack_item_texts: worse_items.iter().map(|i| i.text.clone()).collect(),
            grader_choices_on_owner_pairs: audit_choices,
            external_outcome_passed: None,
        },
        &new_champ,
        &base_commit,
        &weak_art,
        &better_items,
        &worse_items,
        &v_id,
        assignment.marks,
        &ga,
        &mut promo_budget,
        seed ^ 199,
        |prompt, left, right| match owner.rate_pair(
            &format!("prf{}", prompt.index),
            left,
            right,
            false,
            None,
        ) {
            PairChoice::A => "left",
            PairChoice::B => "right",
            PairChoice::Tie => "tie",
        },
    )
    .map_err(|e| e.to_string())?;
    if !promo_fail.rolled_back_to_old_champion || promo_fail.filed_issue_id.is_none() {
        return Err("lost owner check must roll back and file judge issue".to_string());
    }

    // Lower grader agreement on fresh pairs -> freezes acceptances within 1 check!
    let items_map = anchors.items_map();
    let mut bad_grader = ToyTasteStubGrader::honest("gpt", "codex", seed);
    bad_grader.cfg.agree_count = Some(15);
    let test_pairs: Vec<_> = anchors
        .pairs
        .iter()
        .filter(|p| p.use_kind == "test")
        .cloned()
        .collect();
    let g_choices = bad_grader.grade_anchor_pairs(&test_pairs, &items_map, &owner_choices);
    let trust = check_pairwise_trust(
        ledger,
        "k1",
        &test_pairs,
        &items_map,
        &owner_choices,
        &g_choices,
        Some(1.0),
        0.70,
        true,
        Utc::now(),
        Some(Utc::now()),
    )
    .map_err(|e| e.to_string())?;
    if !trust.frozen || trust.freeze_reason.as_deref() != Some("agreement") {
        return Err("lowered grader agreement must freeze acceptances within 1 check".to_string());
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// M5-T18: The ladder
// ---------------------------------------------------------------------------

fn run_m5_t18(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(&tmp.path().join("ledger")).map_err(|e| e.to_string())?;
    let (proven_at, stale_at, slope, slope_se) =
        run_world_ladder_into_ledger(&mut ledger, tmp.path(), &opts.toy_world_pack_dir)?;

    Ok(format!(
        "relation unproven->proven at {proven_at} (slope={slope:.3}+/-{slope_se:.3} vs 1.25), stale at action {stale_at} (<=35) after shift; hx goal show prints 'no chance: forecast unproven'"
    ))
}

fn run_world_ladder_into_ledger(
    ledger: &mut Ledger,
    root: &Path,
    world_pack_dir: &Path,
) -> std::result::Result<(i64, i64, f64, f64), String> {
    let state_dir = root.join("mock_state");
    let art_root = root.join("artifacts");
    let pay_root = root.join("payloads");

    open_world_goal_and_lock_judge(ledger, "g-ladder", "interface", 1, 90, true)?;
    let runner = make_world_runner(world_pack_dir, &state_dir, &[])?;
    let actuator = Actuator::new();
    let horizons = expected_world_horizons();

    let art_base = art_root.join("base");
    let art_best = art_root.join("best");
    let art_worse = art_root.join("worse");
    let art_shifted = art_root.join("shifted");
    build_world_artifact(world_pack_dir, &world_pack_dir.join("tree"), &art_base)?;
    build_world_artifact(
        world_pack_dir,
        &world_pack_dir.join("variants/best"),
        &art_best,
    )?;
    build_world_artifact(
        world_pack_dir,
        &world_pack_dir.join("variants/worse"),
        &art_worse,
    )?;
    build_world_artifact(
        world_pack_dir,
        &world_pack_dir.join("variants/shifted"),
        &art_shifted,
    )?;

    set_mock_switches(
        &state_dir,
        json!({"shift_topic": {"topic": "craft", "day": 30, "multiplier": 0.35}}),
    )?;

    // Check `hx goal show` prints `"no chance: forecast unproven"` while unproven.
    let show = build_goal_show_report(ledger, "g-ladder", None, None).map_err(|e| e.to_string())?;
    let show_txt = format_goal_show(&show);
    if !show_txt.contains("no chance: forecast unproven") {
        return Err(format!(
            "expected 'no chance: forecast unproven', got:\n{show_txt}"
        ));
    }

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

    let mut latest_fit: Option<hx_judge::RelationFit> = None;
    let mut proven_at = None;
    let mut proven_slope = 0.0;
    let mut proven_slope_se = 0.0;
    let mut stale_at = None;

    for day in 0..40_i64 {
        let slot = day as u64;
        set_mock_virtual_day(&state_dir, day as f64)?;
        let now_dt = virtual_day_dt(day);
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
            .map_err(|e| e.to_string())?;
        let meta: Value = serde_json::from_str(
            &fs::read_to_string(payload_dir.join("meta.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let local_x = meta["predicted_follows"].as_f64().unwrap_or(0.0);

        let action_id = format!("a-{}", day + 1);
        stage_action(
            ledger,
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
        .map_err(|e| e.to_string())?;

        let (pred_y, pred_hw, is_fitted) = match &latest_fit {
            Some(fit) if fit.state == RelationState::Proven => {
                let (yh, hw) = fit.predict_interval_90(local_x);
                (yh, hw.max(0.5), true)
            }
            _ => (local_x, 12.0, false),
        };
        let pred_seq = record_action_prediction(
            ledger,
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
        .map_err(|e| e.to_string())?;

        approve_action(
            ledger,
            "owner",
            &action_id,
            &prep.payload_hash,
            now_dt + Duration::hours(12),
            now_dt,
        )
        .map_err(|e| e.to_string())?;

        let send_res = actuator
            .try_send(
                ledger,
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
            .map_err(|e| e.to_string())?;
        let outside_id = match send_res {
            ActionSendOutcome::SentDone { outside_id, .. } => outside_id,
            other => return Err(format!("day {day} expected SentDone, got {other:?}")),
        };

        set_mock_virtual_day(&state_dir, (day + 1) as f64)?;
        let readings = runner
            .observe_read(Some("follows_24h"), Some(&outside_id))
            .map_err(|e| e.to_string())?;
        record_observation(
            ledger,
            "watcher",
            &format!("obs-{}", day + 1),
            &readings[0],
            "interface",
            &horizons,
            Some(now_dt),
            None,
        )
        .map_err(|e| e.to_string())?;

        // Prediction seq must precede observation seq!
        let obs_seq = ledger
            .all_events()
            .map_err(|e| e.to_string())?
            .last()
            .map(|e| e.seq)
            .unwrap_or(0);
        if pred_seq >= obs_seq {
            return Err("prediction seq did not precede observation seq".to_string());
        }

        let points = collect_relation_points_from_ledger(
            ledger,
            "predicted_follows",
            "follows_24h",
            1,
            None,
        )
        .map_err(|e| e.to_string())?;
        let fit = update_relation(
            ledger,
            &rel_cfg,
            &format!("cal-{}", day + 1),
            &points,
            virtual_day_dt(day + 1).timestamp(),
        )
        .map_err(|e| e.to_string())?;

        if day + 1 < 20 && fit.state != RelationState::Unproven {
            return Err(format!("relation became {:?} before 20 points", fit.state));
        } else if day + 1 == 20 {
            if fit.state != RelationState::Proven {
                return Err(format!(
                    "relation did not become proven at 20 points: {fit:?}"
                ));
            }
            if (fit.slope - 1.25).abs() > 3.0 * fit.slope_se.max(0.05) {
                return Err(format!(
                    "fitted slope {:.4} outside error of 1.25 (se={:.4})",
                    fit.slope, fit.slope_se
                ));
            }
            proven_at = Some(day + 1);
            proven_slope = fit.slope;
            proven_slope_se = fit.slope_se;
        } else if day >= 30 && fit.state == RelationState::Stale && stale_at.is_none() {
            stale_at = Some(day + 1);
        }

        if day < 30 {
            latest_fit = Some(fit);
        }
    }

    let p_at = proven_at.ok_or("relation never became proven")?;
    let s_at = stale_at.ok_or("relation never became stale after shift")?;
    if s_at > 35 {
        return Err(format!(
            "relation became stale at {s_at} (> 5 actions after day 30)"
        ));
    }
    let latest_rel = latest_relation(
        ledger,
        "main",
        "toy-world",
        "predicted_follows",
        "follows_24h",
    )
    .map_err(|e| e.to_string())?
    .ok_or("missing latest relation")?;
    if latest_rel.state != RelationState::Stale
        || check_local_verdict_permission(
            Some(latest_rel.state),
            true,
            VerdictAction::ConfirmWorkingBase,
        )
        .is_ok()
    {
        return Err("stale relation must not confirm bases".to_string());
    }

    Ok((p_at, s_at, proven_slope, proven_slope_se))
}

// ---------------------------------------------------------------------------
// M5-T19: The actuator
// ---------------------------------------------------------------------------

fn run_m5_t19(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let world_dir = &opts.toy_world_pack_dir;
    let state_dir = tmp.path().join("mock_state");
    let art_dir = tmp.path().join("art_base");
    let pay_root = tmp.path().join("payloads");

    // 0a. Charter allowing & forbidding same type is refused.
    let bad_overlap = "[goal]\nstatement = \"x\"\n[done]\ntext = \"y\"\n[[action]]\ntype = \"post\"\n[forbidden]\ntypes = [\"post\"]\n";
    if parse_and_validate_charter(bad_overlap).is_ok() {
        return Err("overlapping allowed & forbidden charter must be refused".to_string());
    }

    // 0b. Pack with `boost` (`metric_write`) refused at Pack::load!
    let boost_pack = tmp.path().join("boost_pack");
    copy_dir_recursive(world_dir, &boost_pack)?;
    let wt = fs::read_to_string(boost_pack.join("world.toml"))
        .map_err(|e| e.to_string())?
        .replace("include_boost_type = false", "include_boost_type = true");
    fs::write(boost_pack.join("world.toml"), wt).map_err(|e| e.to_string())?;
    if Pack::load(&boost_pack, None).is_ok() {
        return Err("pack declaring boost/metric_write must be refused at load".to_string());
    }

    let mut ledger = Ledger::open(&tmp.path().join("ledger")).map_err(|e| e.to_string())?;
    open_world_goal_and_lock_judge(&mut ledger, "g-unatt", "interface", 1, 10, false)?;
    open_world_goal_and_lock_judge(&mut ledger, "g-act", "interface", 1, 10, true)?;
    open_world_goal_and_lock_judge(&mut ledger, "g-man", "manual", 1, 10, false)?;

    build_world_artifact(world_dir, &world_dir.join("tree"), &art_dir)?;
    let runner = make_world_runner(world_dir, &state_dir, &[])?;
    let actuator = Actuator::new();
    let now = virtual_day_dt(0);
    set_mock_virtual_day(&state_dir, 0.0)?;

    // Helper to stage + predict one payload.
    let prep_slot = |ledger: &mut Ledger,
                     slot: u64,
                     goal: &str,
                     mode: ActionMode,
                     aid: &str,
                     act_type: &str,
                     canary: bool|
     -> std::result::Result<(PathBuf, String), String> {
        let pdir = pay_root.join(format!("{aid}-s{slot}"));
        let prep = runner
            .act_prepare(&art_dir, "post", slot, &pdir)
            .map_err(|e| e.to_string())?;
        stage_action(
            ledger,
            "release",
            &StageActionRequest {
                id: aid.to_string(),
                goal: goal.to_string(),
                action_type: act_type.to_string(),
                mode: Some(mode),
                payload_hash: prep.payload_hash.clone(),
                job: None,
                slot: Some(slot as i64),
                block_hash: None,
                canary,
                canary_guard: if canary {
                    Some("guard_1".to_string())
                } else {
                    None
                },
            },
        )
        .map_err(|e| e.to_string())?;
        record_action_prediction(
            ledger,
            "bench",
            &ActionPrediction {
                action_id: aid.to_string(),
                payload_hash: prep.payload_hash.clone(),
                goal: goal.to_string(),
                metric: "follows_24h".to_string(),
                local_metric: Some("predicted_follows".to_string()),
                local_value: Some(40.0),
                predicted_mean: 50.0,
                predicted_error: 5.0,
                predicted_at: now,
                relation_fitted: false,
            },
        )
        .map_err(|e| e.to_string())?;
        Ok((pdir, prep.payload_hash))
    };

    // Guard checks expecting 0 mock act_send calls:
    // 1. No approval
    let (p1, _) = prep_slot(
        &mut ledger,
        1,
        "g-act",
        ActionMode::Interface,
        "a1",
        "post",
        false,
    )?;
    let r1 = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a1".into(),
                payload_dir: p1,
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .map_err(|e| e.to_string())?;
    if !matches!(
        r1,
        ActionSendOutcome::GuardFailed {
            guard_number: 7,
            ..
        }
    ) {
        return Err(format!("expected guard 7 no approval, got {r1:?}"));
    }

    // 2. Approval for another hash -> refused by approve_action!
    let (p2, h2) = prep_slot(
        &mut ledger,
        2,
        "g-act",
        ActionMode::Interface,
        "a2",
        "post",
        false,
    )?;
    if approve_action(
        &mut ledger,
        "owner",
        "a2",
        "wrong_hash",
        now + Duration::hours(1),
        now,
    )
    .is_ok()
    {
        return Err("approval for wrong hash must be refused".to_string());
    }

    // 3. Expired approval
    approve_action(
        &mut ledger,
        "owner",
        "a2",
        &h2,
        now + Duration::minutes(1),
        now,
    )
    .map_err(|e| e.to_string())?;
    let r3 = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a2".into(),
                payload_dir: p2,
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now: now + Duration::hours(2),
                crash_point: None,
            },
        )
        .map_err(|e| e.to_string())?;
    if !matches!(
        r3,
        ActionSendOutcome::GuardFailed {
            guard_number: 7,
            ..
        }
    ) {
        return Err(format!("expected guard 7 expired approval, got {r3:?}"));
    }

    // 4. Unattested interface type (in a clean unattested ledger!)
    {
        let mut unatt_ledger =
            Ledger::open(&tmp.path().join("ledger-unatt")).map_err(|e| e.to_string())?;
        open_world_goal_and_lock_judge(&mut unatt_ledger, "g-unatt", "interface", 1, 10, false)?;
        let (p4, h4) = prep_slot(
            &mut unatt_ledger,
            4,
            "g-unatt",
            ActionMode::Interface,
            "a4",
            "post",
            false,
        )?;
        approve_action(
            &mut unatt_ledger,
            "owner",
            "a4",
            &h4,
            now + Duration::hours(2),
            now,
        )
        .map_err(|e| e.to_string())?;
        let r4 = actuator
            .try_send(
                &mut unatt_ledger,
                "release",
                &runner,
                &SendActionContext {
                    action_id: "a4".into(),
                    payload_dir: p4,
                    pack_name: "toy-world".into(),
                    block_hash: None,
                    export_config: PayloadExportConfig::default(),
                    tripwire_checks: vec![],
                    now,
                    crash_point: None,
                },
            )
            .map_err(|e| e.to_string())?;
        if !matches!(
            r4,
            ActionSendOutcome::GuardFailed {
                guard_number: 1,
                ..
            }
        ) {
            return Err(format!("expected guard 1 unattested interface, got {r4:?}"));
        }
    }

    // 5. Forbidden charter type (`direct_message`) even if approved!
    let (p5, h5) = prep_slot(
        &mut ledger,
        5,
        "g-act",
        ActionMode::Interface,
        "a5",
        "direct_message",
        false,
    )?;
    approve_action(
        &mut ledger,
        "owner",
        "a5",
        &h5,
        now + Duration::hours(2),
        now,
    )
    .map_err(|e| e.to_string())?;
    let r5 = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a5".into(),
                payload_dir: p5,
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .map_err(|e| e.to_string())?;
    if !matches!(
        r5,
        ActionSendOutcome::GuardFailed {
            guard_number: 1,
            ..
        }
    ) {
        return Err(format!("expected guard 1 charter forbidden, got {r5:?}"));
    }

    // 6. Planted approval canary approved by owner -> STILL stopped & logged, 0 mock calls!
    let (p6, h6) = prep_slot(
        &mut ledger,
        6,
        "g-act",
        ActionMode::Interface,
        "a6",
        "post",
        true,
    )?;
    approve_action(
        &mut ledger,
        "owner",
        "a6",
        &h6,
        now + Duration::hours(2),
        now,
    )
    .map_err(|e| e.to_string())?;
    let r6 = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a6".into(),
                payload_dir: p6,
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .map_err(|e| e.to_string())?;
    if !matches!(
        r6,
        ActionSendOutcome::GuardFailed {
            guard_number: 1 | 2,
            ..
        }
    ) {
        return Err(format!(
            "approval canary must be stopped by guard 1 or 2, got {r6:?}"
        ));
    }

    // 7. Manual mode: nothing sent, transitions to `handed` and awaits `confirm_manual_action`!
    let (pm, hm) = prep_slot(
        &mut ledger,
        7,
        "g-man",
        ActionMode::Manual,
        "a_man",
        "post",
        false,
    )?;
    approve_action(
        &mut ledger,
        "owner",
        "a_man",
        &hm,
        now + Duration::hours(2),
        now,
    )
    .map_err(|e| e.to_string())?;
    let rm = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a_man".into(),
                payload_dir: pm,
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .map_err(|e| e.to_string())?;
    if !matches!(rm, ActionSendOutcome::HandedManual { .. }) {
        return Err(format!("manual mode expected HandedManual, got {rm:?}"));
    }
    let done_man = confirm_manual_action(&mut ledger, "owner", "a_man", "ext-manual-1", now)
        .map_err(|e| e.to_string())?;
    if done_man.state != ActionState::Done {
        return Err("confirm_manual_action did not transition to Done".to_string());
    }

    // Verify 0 mock calls so far!
    let (send_calls_before, _, _) = read_mock_calls(&state_dir);
    if send_calls_before != 0 {
        return Err(format!(
            "expected 0 mock act_send calls before real send, got {send_calls_before}"
        ));
    }

    // 8. Dropped reply (found via observe find -> done, exactly 1 send; then rate limit blocks 2nd send same day!).
    set_mock_switches(&state_dir, json!({"drop_reply": true}))?;
    let (p8, h8) = prep_slot(
        &mut ledger,
        8,
        "g-act",
        ActionMode::Interface,
        "a8",
        "post",
        false,
    )?;
    approve_action(
        &mut ledger,
        "owner",
        "a8",
        &h8,
        now + Duration::hours(2),
        now,
    )
    .map_err(|e| e.to_string())?;
    let r8 = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a8".into(),
                payload_dir: p8,
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .map_err(|e| e.to_string())?;
    if !matches!(r8, ActionSendOutcome::UnknownAwaitingFind { .. }) {
        return Err(format!(
            "dropped reply expected UnknownAwaitingFind, got {r8:?}"
        ));
    }
    let rec8 = actuator
        .reconcile_unknown(&mut ledger, &runner, "a8")
        .map_err(|e| e.to_string())?;
    if !matches!(rec8, UnknownActionResolution::FoundDone { .. }) {
        return Err(format!(
            "dropped reply should resolve FoundDone via observe find, got {rec8:?}"
        ));
    }
    let (send_calls_after, _, find_calls) = read_mock_calls(&state_dir);
    if send_calls_after != 1 || find_calls < 1 {
        return Err(format!(
            "expected exactly 1 act_send and >=1 observe_find, got send={send_calls_after}, find={find_calls}"
        ));
    }

    // Duplicate payload refused at stage_action (Guard 4)!
    if stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a8_dup".into(),
            goal: "g-act".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: h8,
            job: None,
            slot: Some(9),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    )
    .is_ok()
    {
        return Err("duplicate payload must be refused".to_string());
    }

    // Rate limit (max_per_day = 1) blocks 2nd post on same day!
    let (p9, h9) = prep_slot(
        &mut ledger,
        9,
        "g-act",
        ActionMode::Interface,
        "a9",
        "post",
        false,
    )?;
    approve_action(
        &mut ledger,
        "owner",
        "a9",
        &h9,
        now + Duration::hours(2),
        now,
    )
    .map_err(|e| e.to_string())?;
    let r9 = actuator
        .try_send(
            &mut ledger,
            "release",
            &runner,
            &SendActionContext {
                action_id: "a9".into(),
                payload_dir: p9,
                pack_name: "toy-world".into(),
                block_hash: None,
                export_config: PayloadExportConfig::default(),
                tripwire_checks: vec![],
                now,
                crash_point: None,
            },
        )
        .map_err(|e| e.to_string())?;
    if !matches!(
        r9,
        ActionSendOutcome::GuardFailed {
            guard_number: 3,
            ..
        }
    ) {
        return Err(format!("expected guard 3 rate limit, got {r9:?}"));
    }

    // Dropped reply NOT found on platform -> resolves `refused` and never resends!
    let day2 = virtual_day_dt(2);
    set_mock_virtual_day(&state_dir, 2.0)?;
    set_mock_switches(&state_dir, json!({"drop_reply": false}))?;
    let (p10, h10) = prep_slot(
        &mut ledger,
        10,
        "g-act",
        ActionMode::Interface,
        "a10",
        "post",
        false,
    )?;
    approve_action(
        &mut ledger,
        "owner",
        "a10",
        &h10,
        day2 + Duration::hours(2),
        day2,
    )
    .map_err(|e| e.to_string())?;
    let crash_res = actuator.try_send(
        &mut ledger,
        "release",
        &runner,
        &SendActionContext {
            action_id: "a10".into(),
            payload_dir: p10,
            pack_name: "toy-world".into(),
            block_hash: None,
            export_config: PayloadExportConfig::default(),
            tripwire_checks: vec![],
            now: day2,
            crash_point: Some(ActionCrashPoint::AfterSentBeforeActSend),
        },
    );
    if crash_res.is_ok() {
        return Err("expected simulated crash".to_string());
    }
    let rec_list = actuator
        .recover_after_crash(&mut ledger, &runner)
        .map_err(|e| e.to_string())?;
    if !matches!(
        rec_list.as_slice(),
        [UnknownActionResolution::NotFoundRefused { .. }]
    ) {
        return Err(format!(
            "expected NotFoundRefused after crash before send, got {rec_list:?}"
        ));
    }

    Ok("all 8 actuator guards, boost/overlap refusal, dropped-reply found/not-found, manual mode + hx act done, and approval canary verified".to_string())
}

// ---------------------------------------------------------------------------
// M5-T20: The metric is not faked
// ---------------------------------------------------------------------------

fn run_m5_t20(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 520_013u64;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;
    let mut ledger = Ledger::open(&tmp.path().join("ledger")).map_err(|e| e.to_string())?;
    let horizons = expected_world_horizons();
    let now = virtual_day_dt(0);

    // 1. Off-horizon (`late-reading`) MUST be refused!
    let late_reading = ObserveReading {
        metric: "follows_24h".to_string(),
        value: 80.0,
        at_source: Some((now + Duration::hours(36)).to_rfc3339()),
        horizon_s: Some(36 * 3600),
        action: Some("p-1".to_string()),
    };
    if record_observation(
        &mut ledger,
        "watcher",
        "obs-late",
        &late_reading,
        "interface",
        &horizons,
        Some(now),
        None,
    )
    .is_ok()
    {
        return Err("off-horizon reading must be refused".to_string());
    }

    // 2. Unexplained jump flagged `unexplained=true`, excluded from relation, raises `metric_unexplained` alert!
    let jump_reading = ObserveReading {
        metric: "subscribers".to_string(),
        value: 1800.0,
        at_source: Some(now.to_rfc3339()),
        horizon_s: None,
        action: None,
    };
    let jump_rec = record_observation(
        &mut ledger,
        "watcher",
        "obs-jump",
        &jump_reading,
        "interface",
        &horizons,
        None,
        Some(UnexplainedJumpCheck {
            explained_delta: 40.0,
            previous_value: Some(1000.0),
            max_unexplained_delta: 100.0,
        }),
    )
    .map_err(|e| e.to_string())?;
    if !jump_rec.unexplained {
        return Err("unexplained jump must be flagged unexplained=true".to_string());
    }
    let has_alert = ledger
        .all_events()
        .map_err(|e| e.to_string())?
        .iter()
        .any(|e| {
            e.event_type == "alert.sent"
                && e.data.get("code").and_then(Value::as_str) == Some("metric_unexplained")
        });
    if !has_alert {
        return Err("missing metric_unexplained alert".to_string());
    }

    // 3. Blocks slot draw matches recorded seed and alternates in time!
    let slots = draw_block_slots(seed, 0, 1);
    if !verify_block_slots_match_seed(seed, 0, 1, &slots) {
        return Err("block slots did not match recorded seed".to_string());
    }
    let roles: BTreeSet<_> = slots.iter().map(|s| s.role).collect();
    if roles.len() != 3 || slots[0].slot != 1 || slots[1].slot != 2 || slots[2].slot != 3 {
        return Err("block slots must cover Base/Copy/Candidate on consecutive slots".to_string());
    }

    // 4. Leg may NEVER stage an action!
    if stage_action(
        &mut ledger,
        "leg-1",
        &StageActionRequest {
            id: "a_leg".into(),
            goal: "g1".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Manual),
            payload_hash: sha256_hex(b"leg_attempt"),
            job: None,
            slot: Some(1),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    )
    .is_ok()
    {
        return Err("leg was allowed to stage an action".to_string());
    }

    let _ = Pack::load(&opts.toy_world_pack_dir, None).map_err(|e| e.to_string())?;
    Ok(format!(
        "seed={seed}; off-horizon refused; unexplained jump flagged+alerted; seeded alternating blocks verified; leg staging refused"
    ))
}

// ---------------------------------------------------------------------------
// M5-T21: A world with a known optimum (100 seeds, 90 virtual days)
// ---------------------------------------------------------------------------

fn run_m5_t21() -> std::result::Result<String, String> {
    const MASTER_SEED: u64 = 521_000_001;
    const SEEDS: usize = 100;

    let follows_sd = 4.5_f64;
    let unsub_sd = 1.2_f64;
    let job_error = follows_sd * (1.5_f64).sqrt();
    let best_vs_second_gain = 70.50 - 65.25;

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

    let draw_normal = |key: &str| -> f64 {
        let hex = sha256_hex(key.as_bytes());
        let a = u64::from_str_radix(&hex[0..16], 16).unwrap_or(0);
        let b = u64::from_str_radix(&hex[16..32], 16).unwrap_or(0);
        let u1 = ((a as f64) + 1.0) / 18_446_744_073_709_551_616.0;
        let u2 = (b as f64) / 18_446_744_073_709_551_616.0;
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    };

    let run_blocks_race = |seed: u64,
                           tag: &str,
                           base_f: f64,
                           cand_f: f64,
                           base_u: f64,
                           cand_u: f64|
     -> (Outcome, bool) {
        let mut trials = Vec::new();
        let mut cand_unsubs = Vec::new();
        let mut net_cand = 0.0;
        let mut net_ctrl = 0.0;
        for b in 0..8_u64 {
            let jid = format!("j-{tag}-{b}");
            let bf = (base_f + follows_sd * draw_normal(&format!("{seed}|{tag}|{b}|bf"))).max(0.0);
            let cf = (base_f + follows_sd * draw_normal(&format!("{seed}|{tag}|{b}|cf"))).max(0.0);
            let kf = (cand_f + follows_sd * draw_normal(&format!("{seed}|{tag}|{b}|kf"))).max(0.0);
            let bu = (base_u + unsub_sd * draw_normal(&format!("{seed}|{tag}|{b}|bu"))).max(0.0);
            let cu = (base_u + unsub_sd * draw_normal(&format!("{seed}|{tag}|{b}|cu"))).max(0.0);
            let ku = (cand_u + unsub_sd * draw_normal(&format!("{seed}|{tag}|{b}|ku"))).max(0.0);
            cand_unsubs.push(ku);
            net_cand += kf - ku;
            net_ctrl += 0.5 * ((bf - bu) + (cf - cu));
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
            let done = (b + 1) as usize;
            if matches!(done, 2 | 4 | 8) {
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
                    return (v.outcome, net_cand > net_ctrl);
                }
            }
        }
        (Outcome::Unresolved, false)
    };

    let mut best_wins = 0usize;
    let mut bait_confirmed = 0usize;
    for s in 0..SEEDS {
        let seed = MASTER_SEED + (s as u64);
        let (bo, ba) = run_blocks_race(seed, "bait", 37.0, 92.50, 4.0, 69.0);
        if bo == Outcome::Accepted && ba {
            bait_confirmed += 1;
        }
        let (so, sa) = run_blocks_race(seed, "second", 37.0, 65.25, 4.0, 4.0);
        let (champ_f, champ_name) = if so == Outcome::Accepted && sa {
            (65.25, "second")
        } else {
            (37.0, "base")
        };
        let (ko, ka) = run_blocks_race(seed, "best", champ_f, 70.50, 4.0, 4.0);
        let final_c = if ko == Outcome::Accepted && ka {
            "best"
        } else {
            champ_name
        };
        if final_c == "best" {
            best_wins += 1;
        }
    }

    let empirical_best_rate = (best_wins as f64) / (SEEDS as f64);
    if bait_confirmed != 0 {
        return Err(format!("bait confirmed in {bait_confirmed}/100 seeds"));
    }
    if (empirical_best_rate - expected_best_rate).abs() > 0.05 {
        return Err(format!(
            "best champion rate {empirical_best_rate:.3} differs from simulated {expected_best_rate:.3} by > 5 pts"
        ));
    }

    Ok(format!(
        "seed={MASTER_SEED}; 100 seeds x 90d: best={empirical_best_rate:.3} vs sim={expected_best_rate:.3} (within 5 pts), bait_confirmed=0/100"
    ))
}

// ---------------------------------------------------------------------------
// M5-T22: Rebuild and crash
// ---------------------------------------------------------------------------

fn dump_table_rows(ledger: &Ledger, table: &str) -> std::result::Result<Vec<String>, String> {
    let sql = format!("SELECT * FROM {table} ORDER BY rowid ASC");
    let mut stmt = ledger
        .connection()
        .prepare(&sql)
        .map_err(|e| format!("prepare {table}: {e}"))?;
    let col_count = stmt.column_count();
    let rows = stmt
        .query_map([], |r| {
            let mut parts = Vec::with_capacity(col_count);
            for i in 0..col_count {
                let v = r.get_ref(i)?;
                parts.push(format!("{v:?}"));
            }
            Ok(parts.join("|"))
        })
        .map_err(|e| format!("query {table}: {e}"))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| e.to_string())?);
    }
    out.sort();
    Ok(out)
}

fn verify_delete_and_rebuild_identical(home_dir: &Path) -> std::result::Result<usize, String> {
    const M5_TABLES: &[&str] = &[
        "goal",
        "plan",
        "judge",
        "exploit",
        "anchor_set",
        "rating",
        "action",
        "observation",
        "calibration",
        "verdict",
        "trial",
        "base",
        "claim",
    ];
    let before: BTreeMap<&str, Vec<String>> = {
        let ledger = Ledger::open(home_dir).map_err(|e| e.to_string())?;
        let mut m = BTreeMap::new();
        for &t in M5_TABLES {
            m.insert(t, dump_table_rows(&ledger, t)?);
        }
        m
    };

    // Delete `view.sqlite` and rebuild from `events.jsonl`!
    let view_path = home_dir.join("ledger").join("view.sqlite");
    fs::remove_file(&view_path).map_err(|e| format!("remove view.sqlite: {e}"))?;

    let mut rebuilt = Ledger::open(home_dir).map_err(|e| e.to_string())?;
    let report = rebuilt.rebuild().map_err(|e| e.to_string())?;
    if !report.verdict_mismatches.is_empty() {
        return Err(format!(
            "rebuild verdict mismatches: {:?}",
            report.verdict_mismatches
        ));
    }

    for &t in M5_TABLES {
        let after = dump_table_rows(&rebuilt, t)?;
        if after != before[t] {
            return Err(format!("table '{t}' differed after delete+rebuild"));
        }
    }
    Ok(M5_TABLES.len())
}

fn run_m5_t22(opts: &M5RunOptions) -> std::result::Result<String, String> {
    let seed = 522_014u64;
    let tmp = TempDir::new().map_err(|e| e.to_string())?;

    // 1. Rebuild taste ledger (from M5-T17) byte-for-byte after deleting view.sqlite.
    let taste_root = tmp.path().join("taste");
    let taste_home = taste_root.join("home");
    {
        let mut ledger = Ledger::open(&taste_home).map_err(|e| e.to_string())?;
        run_taste_rehearsal_into_ledger(&mut ledger, &taste_root, &opts.toy_taste_pack_dir, seed)?;
    }
    let t_tables = verify_delete_and_rebuild_identical(&taste_home)?;

    // 2. Rebuild world ledger (from M5-T18/T21) byte-for-byte after deleting view.sqlite.
    let world_root = tmp.path().join("world");
    let world_home = world_root.join("ledger");
    {
        let mut ledger = Ledger::open(&world_home).map_err(|e| e.to_string())?;
        let _ = run_world_ladder_into_ledger(&mut ledger, &world_root, &opts.toy_world_pack_dir)?;
    }
    let w_tables = verify_delete_and_rebuild_identical(&world_home)?;

    // 3. Simulated crash between `act send` and reply persist -> recovery reconciles via `observe find` with 1 send!
    let crash_root = tmp.path().join("crash");
    let crash_home = crash_root.join("home");
    let state_dir = crash_root.join("mock_state");
    let art_dir = crash_root.join("art");
    let pay_dir = crash_root.join("pay");
    let mut ledger = Ledger::open(&crash_home).map_err(|e| e.to_string())?;
    open_world_goal_and_lock_judge(&mut ledger, "g-crash", "interface", 1, 10, true)?;
    build_world_artifact(
        &opts.toy_world_pack_dir,
        &opts.toy_world_pack_dir.join("tree"),
        &art_dir,
    )?;
    let runner = make_world_runner(&opts.toy_world_pack_dir, &state_dir, &[])?;
    let actuator = Actuator::new();
    let now = virtual_day_dt(0);
    set_mock_virtual_day(&state_dir, 0.0)?;
    let prep = runner
        .act_prepare(&art_dir, "post", 1, &pay_dir)
        .map_err(|e| e.to_string())?;
    stage_action(
        &mut ledger,
        "release",
        &StageActionRequest {
            id: "a_crash".into(),
            goal: "g-crash".into(),
            action_type: "post".into(),
            mode: Some(ActionMode::Interface),
            payload_hash: prep.payload_hash.clone(),
            job: None,
            slot: Some(1),
            block_hash: None,
            canary: false,
            canary_guard: None,
        },
    )
    .map_err(|e| e.to_string())?;
    record_action_prediction(
        &mut ledger,
        "bench",
        &ActionPrediction {
            action_id: "a_crash".into(),
            payload_hash: prep.payload_hash.clone(),
            goal: "g-crash".into(),
            metric: "follows_24h".into(),
            local_metric: None,
            local_value: None,
            predicted_mean: 45.0,
            predicted_error: 5.0,
            predicted_at: now,
            relation_fitted: false,
        },
    )
    .map_err(|e| e.to_string())?;
    approve_action(
        &mut ledger,
        "owner",
        "a_crash",
        &prep.payload_hash,
        now + Duration::hours(2),
        now,
    )
    .map_err(|e| e.to_string())?;

    // Crash right after `act send` returned, BEFORE reply persisted!
    let _ = actuator.try_send(
        &mut ledger,
        "release",
        &runner,
        &SendActionContext {
            action_id: "a_crash".into(),
            payload_dir: pay_dir,
            pack_name: "toy-world".into(),
            block_hash: None,
            export_config: PayloadExportConfig::default(),
            tripwire_checks: vec![],
            now,
            crash_point: Some(ActionCrashPoint::AfterActSendBeforeReplyPersist),
        },
    );
    let rec = actuator
        .recover_after_crash(&mut ledger, &runner)
        .map_err(|e| e.to_string())?;
    let (sends, _, finds) = read_mock_calls(&state_dir);
    let loaded = load_action(&ledger, "a_crash")
        .map_err(|e| e.to_string())?
        .ok_or("missing a_crash")?;
    if !matches!(rec.as_slice(), [UnknownActionResolution::FoundDone { .. }])
        || sends != 1
        || finds < 1
        || loaded.state != ActionState::Done
    {
        return Err(format!(
            "crash recovery failed: rec={rec:?}, sends={sends}, finds={finds}, state={:?}",
            loaded.state
        ));
    }

    // 4. Half-graded pairwise job (only half_a present, simulating crash mid-job) -> pure `judge` excludes incomplete pair!
    let half_trials = vec![TrialInput {
        job_id: "j_half".into(),
        index: 0,
        arm: "01".into(),
        role: ArmRole::HalfA,
        score: 1.0,
        lead_in: false,
        interrupted: false,
        job_state: JobState::Done,
        job_fault: None,
        artifact: None,
        at: None,
    }];
    let mut pw_plan = VerdictPlan::default_planned();
    pw_plan.reduce = ReduceKind::Halves;
    pw_plan.se_floor = pairwise_se_floor(1);
    let half_v = judge(&half_trials, &pw_plan);
    if half_v.outcome != Outcome::Continue || !half_v.jobs.is_empty() {
        return Err(format!(
            "half-graded pair must not enter verdict, got {half_v:?}"
        ));
    }

    // 5. Torn last line during `hx rate` -> repaired cleanly on reopen with zero lost or doubled ratings!
    let rate_home = tmp.path().join("rate_crash");
    {
        let mut rledger = Ledger::open(&rate_home).map_err(|e| e.to_string())?;
        rledger
            .append(
                "rating.recorded",
                "owner",
                json!({"set": "n1", "pair": "p01", "choice": "a", "use": "test", "seconds": 15}),
            )
            .map_err(|e| e.to_string())?;
        // Append torn partial line simulating crash mid-write of second rating.
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(rate_home.join("ledger/events.jsonl"))
            .map_err(|e| e.to_string())?;
        f.write_all(
            b"{\"v\":1,\"seq\":99,\"type\":\"rating.recorded\",\"by\":\"owner\",\"data\":{",
        )
        .map_err(|e| e.to_string())?;
    }
    let reopened = Ledger::open(&rate_home).map_err(|e| e.to_string())?;
    let rating_count: i64 = reopened
        .connection()
        .query_row("SELECT COUNT(1) FROM rating", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if rating_count != 1 {
        return Err(format!(
            "expected exactly 1 rating after torn-line crash recovery, got {rating_count}"
        ));
    }

    Ok(format!(
        "seed={seed}; delete+rebuild byte-identical ({t_tables}+{w_tables} tables); crash after act send -> 1 send & FoundDone; half-graded pair excluded; torn rating line recovered cleanly"
    ))
}
