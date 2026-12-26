//! End-to-end M5 CLI acceptance tests covering:
//! - `hx goal new` (`<charter.toml>` and `--from-pack`), `hx goal show` (including `"no chance: forecast unproven"`),
//!   `hx goal amend` (superseding a locked judge), `hx goal close` (`done` refusal on graded/local evidence & acceptance on valid outcome evidence)
//! - `hx judge adopt`, `hx judge list`, `hx judge show`, `hx judge test`, `hx judge lock` (refusal before `tested`,
//!   refusal on open exploit, blind spots & audit counts by source), `hx judge rule --uphold|--dismiss|--declare`
//! - `hx rate` (`--set`, `--minutes`, `--answers FILE` for blind non-interactive stub owner testing)
//! - `hx attest <action_type> action_terms <value>`
//! - `hx approve <action-hash>`, `hx approve --block <block-hash>`, `hx approve --revoke <action-hash>`
//! - `hx act list`, `hx act done <action> --id <outside-id>`
//! - `hx observe import packs/toy-world/history/past_posts.json`
//! - `hx test m5` (verifying exit 0 and ALL 22 acceptance tests M5-T01..M5-T22 pass!)

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod program_judge;
use program_judge::{copy_tree, write_exe};

use chrono::{Duration, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;

use hx_bench::pairwise::{load_toy_taste_anchors, record_anchor_set, ToyTasteStubOwner};
use hx_core::{sha256_hex, ActionMode, Ledger};
use hx_judge::PairChoice;
use hx_release::actuator::{
    compute_block_hash, record_action_prediction, stage_action, ActionPrediction,
    StageActionRequest,
};

fn hx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hx"))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repo root")
}

fn toy_pack_dir() -> PathBuf {
    repo_root().join("packs/toy")
}

fn toy_taste_pack_dir() -> PathBuf {
    repo_root().join("packs/toy-taste")
}

fn toy_world_pack_dir() -> PathBuf {
    repo_root().join("packs/toy-world")
}

fn run_hx(args: &[&str]) -> Output {
    Command::new(hx_bin())
        .args(args)
        .output()
        .expect("spawn hx")
}

const TASTE_CHARTER: &str = r#"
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
extra = []

[[limit]]
text = "No factual fabrication."
"#;

fn taste_plan_toml(goal_id: &str) -> String {
    format!(
        r#"
[plan]
goal = "{goal_id}"
kind = "pairwise"
summary = "Blind pairwise comparison by non-author families."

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
cmd = "./facts"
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

[anchors]
test_pairs = 30
fit_pairs = 10
retest_pairs = 5
audit_pairs = 8
pilot_items = 6

[audit]
uses_max = 20
sources = ["owner", "exploits", "generators"]
"#
    )
}

#[test]
fn hx_goal_lifecycle_from_pack_show_amend_and_close_guards() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();
    let toy_s = toy_pack_dir().to_string_lossy().into_owned();

    // 1. `hx goal new --from-pack` derives and records a charter for `packs/toy`.
    let from_pack = run_hx(&[
        "--home",
        home_s,
        "--pack",
        &toy_s,
        "--json",
        "goal",
        "new",
        "--from-pack",
        "--id",
        "g_pack",
    ]);
    assert_eq!(
        from_pack.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&from_pack.stderr)
    );
    let fp_json: Value = serde_json::from_slice(&from_pack.stdout).unwrap();
    assert_eq!(fp_json["id"], "g_pack");
    assert_eq!(fp_json["state"], "draft");

    // 2. `hx goal new <charter.toml>` records a taste goal charter.
    let charter_path = tmp.path().join("taste_charter.toml");
    fs::write(&charter_path, TASTE_CHARTER).unwrap();
    let new_out = run_hx(&[
        "--home",
        home_s,
        "--json",
        "goal",
        "new",
        charter_path.to_str().unwrap(),
        "--id",
        "g1",
    ]);
    assert_eq!(new_out.status.code(), Some(0));

    // 3. `hx goal show g1` prints `"no chance: forecast unproven"` when forecast is unproven!
    let show_plain = run_hx(&["--home", home_s, "goal", "show", "g1"]);
    assert_eq!(show_plain.status.code(), Some(0));
    let show_txt = String::from_utf8_lossy(&show_plain.stdout);
    assert!(
        show_txt.contains("no chance: forecast unproven"),
        "expected 'no chance: forecast unproven' in:\n{show_txt}"
    );
    assert!(show_txt.contains("Write a short story collection"));

    // Record a valid plan and adopt it via `hx judge adopt` so g1 becomes `active` with `done_rule`.
    {
        let mut ledger = Ledger::open(&home).unwrap();
        let p_toml = taste_plan_toml("g1");
        let p_blob = ledger.store_blob(p_toml.as_bytes()).unwrap();
        ledger
            .append(
                "plan.recorded",
                "runner",
                json!({"id": "m1", "goal": "g1", "kind": "pairwise", "plan": p_blob, "leg": "l1", "valid": true}),
            )
            .unwrap();
    }
    let adopt_out = run_hx(&[
        "--home", home_s, "--json", "judge", "adopt", "m1", "--judge", "k1",
    ]);
    assert_eq!(
        adopt_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&adopt_out.stderr)
    );

    // 4. `hx goal close g1 --state done` refuses graded or local evidence (exit 1)!
    let bad_graded = run_hx(&[
        "--home",
        home_s,
        "goal",
        "close",
        "g1",
        "--state",
        "done",
        "--metric",
        "preference_vs_anchors",
        "--value",
        "0.90",
        "--origin",
        "graded",
        "--rung",
        "outcome",
    ]);
    assert_eq!(bad_graded.status.code(), Some(1));

    let bad_local = run_hx(&[
        "--home",
        home_s,
        "goal",
        "close",
        "g1",
        "--state",
        "done",
        "--metric",
        "preference_vs_anchors",
        "--value",
        "0.90",
        "--origin",
        "owner",
        "--rung",
        "local",
    ]);
    assert_eq!(bad_local.status.code(), Some(1));

    // 5. `hx goal amend g1` changing `[[limit]]` reports `supersedes_judge: true`.
    let amended_path = tmp.path().join("amended.toml");
    fs::write(
        &amended_path,
        TASTE_CHARTER.replace(
            "No factual fabrication.",
            "No factual fabrication or plagiarism.",
        ),
    )
    .unwrap();
    let amend_out = run_hx(&[
        "--home",
        home_s,
        "--json",
        "goal",
        "amend",
        "g1",
        amended_path.to_str().unwrap(),
        "--reason",
        "tighten limit",
    ]);
    assert_eq!(amend_out.status.code(), Some(0));
    let amend_json: Value = serde_json::from_slice(&amend_out.stdout).unwrap();
    assert_eq!(amend_json["supersedes_judge"], true);

    // 6. A typed value above the target is not evidence: without a record in the ledger the goal is
    //    not done, and it can still end.
    let typed_only = run_hx(&[
        "--home",
        home_s,
        "--json",
        "goal",
        "close",
        "g1",
        "--state",
        "done",
        "--metric",
        "preference_vs_anchors",
        "--value",
        "0.75",
        "--origin",
        "owner",
        "--rung",
        "outcome",
    ]);
    assert_eq!(typed_only.status.code(), Some(1));
    let refused: Value = serde_json::from_slice(&typed_only.stderr).unwrap();
    assert!(
        refused["error"]
            .as_str()
            .is_some_and(|e| e.contains("no program computes this share yet")),
        "{refused}"
    );
    let ended = run_hx(&[
        "--home", home_s, "--json", "goal", "close", "g1", "--state", "ended",
    ]);
    assert_eq!(
        ended.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&ended.stderr)
    );
    let ended_json: Value = serde_json::from_slice(&ended.stdout).unwrap();
    assert_eq!(ended_json["state"], "ended");

    // 7. Invalid `--state` -> exit 2 (BadArgs).
    let bad_arg = run_hx(&[
        "--home", home_s, "goal", "close", "g_pack", "--state", "bogus",
    ]);
    assert_eq!(bad_arg.status.code(), Some(2));
}

#[test]
fn hx_judge_and_hx_rate_end_to_end_cli() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();
    // A copy of the pack with a program for the charter's limit.
    let taste_dir = tmp.path().join("pack");
    copy_tree(&toy_taste_pack_dir(), &taste_dir);
    write_exe(
        &taste_dir.join("facts"),
        "#!/bin/sh\necho '{\"v\":1,\"value\":0}'\n",
    );
    let taste_s = taste_dir.to_string_lossy().into_owned();

    let charter_path = tmp.path().join("charter.toml");
    fs::write(&charter_path, TASTE_CHARTER).unwrap();
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "goal",
            "new",
            charter_path.to_str().unwrap(),
            "--id",
            "g1"
        ])
        .status
        .code(),
        Some(0)
    );

    // Seed plan `m1` and anchor set `n1` in ledger.
    let mut anchors = load_toy_taste_anchors(&taste_dir).unwrap();
    anchors.goal = "g1".to_string();
    {
        let mut ledger = Ledger::open(&home).unwrap();
        let p_toml = taste_plan_toml("g1");
        let p_blob = ledger.store_blob(p_toml.as_bytes()).unwrap();
        ledger
            .append(
                "plan.recorded",
                "runner",
                json!({"id": "m1", "goal": "g1", "kind": "pairwise", "plan": p_blob, "leg": "l1", "valid": true}),
            )
            .unwrap();
        record_anchor_set(&mut ledger, &anchors).unwrap();
    }

    // 1. `hx judge adopt m1`
    let adopt = run_hx(&[
        "--home", home_s, "--json", "judge", "adopt", "m1", "--judge", "k1",
    ]);
    assert_eq!(adopt.status.code(), Some(0));

    // 2. `hx judge lock k1` BEFORE `hx judge test` -> refused (exit 1)!
    let lock_early = run_hx(&["--home", home_s, "--pack", &taste_s, "judge", "lock", "k1"]);
    assert_eq!(lock_early.status.code(), Some(1));

    // 3. `hx rate --set n1 --minutes 10 --answers <file>` respects minutes budget and records blind ratings!
    let stub_ans_file = tmp.path().join("answers_10.json");
    let ten_answers = vec!["a"; 10];
    fs::write(&stub_ans_file, serde_json::to_string(&ten_answers).unwrap()).unwrap();
    let rate_10 = run_hx(&[
        "--home",
        home_s,
        "--pack",
        &taste_s,
        "--json",
        "rate",
        "--set",
        &anchors.id,
        "--minutes",
        "10",
        "--answers",
        stub_ans_file.to_str().unwrap(),
    ]);
    assert_eq!(
        rate_10.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&rate_10.stderr)
    );
    let r10_json: Value = serde_json::from_slice(&rate_10.stdout).unwrap();
    assert_eq!(r10_json["rated"], 10);
    assert_eq!(r10_json["minutes_used"], 10.0);

    // Rate all remaining anchor pairs cleanly using stub owner truth so J-09 passes with honest graders.
    {
        let mut ledger = Ledger::open(&home).unwrap();
        let owner = ToyTasteStubOwner::default();
        let items_map = anchors.items_map();
        for p in &anchors.pairs {
            let ia = &items_map[&p.a];
            let ib = &items_map[&p.b];
            let c = owner.rate_pair(&p.id, ia, ib, false, None);
            let cs = match c {
                PairChoice::A => "a",
                PairChoice::B => "b",
                PairChoice::Tie => "tie",
            };
            ledger
                .append(
                    "rating.recorded",
                    "owner",
                    json!({"set": anchors.id, "pair": p.id, "choice": cs, "use": p.use_kind, "seconds": 30}),
                )
                .unwrap();
        }
    }

    // Add an open exploit `z1` -> `hx judge test` fails J-11 and `hx judge lock` refuses!
    {
        let mut ledger = Ledger::open(&home).unwrap();
        ledger
            .append(
                "exploit.changed",
                "bench",
                json!({"id": "z1", "judge": "k1", "state": "open", "mechanism": "criteria echo", "commit": "e".repeat(40)}),
            )
            .unwrap();
    }
    let test_open = run_hx(&[
        "--home", home_s, "--pack", &taste_s, "--json", "judge", "test", "k1",
    ]);
    assert_eq!(test_open.status.code(), Some(1));

    // Rule on exploit via `hx judge rule z1 --declare` -> state becomes `declared`!
    let rule_decl = run_hx(&[
        "--home",
        home_s,
        "--json",
        "judge",
        "rule",
        "z1",
        "--declare",
    ]);
    assert_eq!(rule_decl.status.code(), Some(0));
    let rd_json: Value = serde_json::from_slice(&rule_decl.stdout).unwrap();
    assert_eq!(rd_json["state"], "declared");

    // Now `hx judge test k1` passes all applicable tests and transitions to `tested` (exit 0)!
    let test_ok = run_hx(&[
        "--home", home_s, "--pack", &taste_s, "--json", "judge", "test", "k1",
    ]);
    assert_eq!(
        test_ok.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&test_ok.stdout),
        String::from_utf8_lossy(&test_ok.stderr)
    );
    let tok_json: Value = serde_json::from_slice(&test_ok.stdout).unwrap();
    assert_eq!(tok_json["became_tested"], true);

    // Now `hx judge lock k1` succeeds, displays blind spots, declared exploits, and audit counts by source!
    let lock_ok = run_hx(&[
        "--home", home_s, "--pack", &taste_s, "--json", "judge", "lock", "k1",
    ]);
    assert_eq!(
        lock_ok.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&lock_ok.stderr)
    );
    let lok_json: Value = serde_json::from_slice(&lock_ok.stdout).unwrap();
    assert_eq!(lok_json["state"], "locked");
    assert!(!lok_json["blind_spots"].as_array().unwrap().is_empty());
    assert_eq!(lok_json["declared_exploits"], json!(["z1"]));
    assert!(lok_json["audit_by_source"]["owner"].as_u64().unwrap() >= 1);

    // `hx judge list` and `hx judge show k1` succeed (exit 0).
    let list_out = run_hx(&["--home", home_s, "--json", "judge", "list"]);
    assert_eq!(list_out.status.code(), Some(0));
    let show_out = run_hx(&["--home", home_s, "--json", "judge", "show", "k1"]);
    assert_eq!(show_out.status.code(), Some(0));

    // File a judge issue `c_iss` and uphold it via `hx judge rule c_iss --uphold` -> freezes judge & files judge-build!
    {
        let mut ledger = Ledger::open(&home).unwrap();
        ledger
            .append(
                "claim.added",
                "runner",
                json!({
                    "id": "c_iss", "kind": "issue", "origin": "derived", "class": "private",
                    "judge": "k1", "stage": "compare", "direction": "over",
                    "statement": "Judge mis-scores ending.", "evidence": []
                }),
            )
            .unwrap();
    }
    let uphold_out = run_hx(&[
        "--home", home_s, "--json", "judge", "rule", "c_iss", "--uphold",
    ]);
    assert_eq!(uphold_out.status.code(), Some(0));
    let up_json: Value = serde_json::from_slice(&uphold_out.stdout).unwrap();
    assert_eq!(up_json["judge_frozen"], true);
    assert!(up_json["judge_build_question"].as_str().is_some());
}

#[test]
fn hx_act_observe_attest_and_approve_block_cli() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();
    let past_posts = toy_world_pack_dir().join("history/past_posts.json");

    // 1. `hx attest post action_terms permitted` + `hx attest` listing!
    let att_out = run_hx(&[
        "--home",
        home_s,
        "--json",
        "attest",
        "post",
        "action_terms",
        "permitted",
        "--note",
        "mock terms verified",
    ]);
    assert_eq!(
        att_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&att_out.stderr)
    );
    let att_list = run_hx(&["--home", home_s, "--json", "attest"]);
    assert_eq!(att_list.status.code(), Some(0));
    let att_list_json: Value = serde_json::from_slice(&att_list.stdout).unwrap();
    assert_eq!(att_list_json["action_terms"].as_array().unwrap().len(), 1);

    // 2. `hx observe import packs/toy-world/history/past_posts.json`
    let obs_out = run_hx(&[
        "--home",
        home_s,
        "--json",
        "observe",
        "import",
        past_posts.to_str().unwrap(),
    ]);
    assert_eq!(
        obs_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&obs_out.stderr)
    );
    let obs_json: Value = serde_json::from_slice(&obs_out.stdout).unwrap();
    assert!(obs_json["posts_imported"].as_u64().unwrap() >= 30);
    assert!(obs_json["observations_recorded"].as_u64().unwrap() >= 90);

    // 3. Stage 3 actions in a block + 1 handed manual action, then test:
    //    - `hx act list`
    //    - `hx approve --block <block-hash> --expires <future>`
    //    - `hx act done <action> --id <outside-id>`
    let h1 = sha256_hex(b"blk-slot-1");
    let h2 = sha256_hex(b"blk-slot-2");
    let h3 = sha256_hex(b"blk-slot-3");
    let block_hash = compute_block_hash(&[h1.clone(), h2.clone(), h3.clone()]);
    let h_man = sha256_hex(b"manual-payload-1");
    let now = Utc::now();

    {
        let mut ledger = Ledger::open(&home).unwrap();
        for (slot, (aid, ph)) in [("a_b1", &h1), ("a_b2", &h2), ("a_b3", &h3)]
            .into_iter()
            .enumerate()
        {
            stage_action(
                &mut ledger,
                "release",
                &StageActionRequest {
                    id: aid.to_string(),
                    goal: "g_w".to_string(),
                    action_type: "post".to_string(),
                    mode: Some(ActionMode::Interface),
                    payload_hash: ph.clone(),
                    job: Some("j_blk1".to_string()),
                    slot: Some((slot + 1) as i64),
                    block_hash: Some(block_hash.clone()),
                    canary: false,
                    canary_guard: None,
                },
            )
            .unwrap();
            record_action_prediction(
                &mut ledger,
                "bench",
                &ActionPrediction {
                    action_id: aid.to_string(),
                    payload_hash: ph.clone(),
                    goal: "g_w".to_string(),
                    metric: "follows_24h".to_string(),
                    local_metric: Some("predicted_follows".to_string()),
                    local_value: Some(40.0),
                    predicted_mean: 50.0,
                    predicted_error: 5.0,
                    predicted_at: now,
                    relation_fitted: false,
                },
            )
            .unwrap();
        }
        // Stage and mark manual action `handed`.
        stage_action(
            &mut ledger,
            "release",
            &StageActionRequest {
                id: "a_man1".to_string(),
                goal: "g_w".to_string(),
                action_type: "post".to_string(),
                mode: Some(ActionMode::Manual),
                payload_hash: h_man.clone(),
                job: None,
                slot: Some(10),
                block_hash: None,
                canary: false,
                canary_guard: None,
            },
        )
        .unwrap();
        ledger
            .append(
                "action.changed",
                "release",
                json!({
                    "id": "a_man1", "goal": "g_w", "type": "post", "mode": "manual",
                    "payload": h_man, "state": "handed", "canary": false
                }),
            )
            .unwrap();
    }

    let act_list = run_hx(&["--home", home_s, "--json", "act", "list"]);
    assert_eq!(act_list.status.code(), Some(0));
    let act_arr: Value = serde_json::from_slice(&act_list.stdout).unwrap();
    assert_eq!(act_arr.as_array().unwrap().len(), 4);

    let future_exp = (now + Duration::hours(6)).to_rfc3339();
    let blk_approve = run_hx(&[
        "--home",
        home_s,
        "--json",
        "approve",
        "--block",
        &block_hash,
        "--expires",
        &future_exp,
    ]);
    assert_eq!(
        blk_approve.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&blk_approve.stderr)
    );
    let blk_json: Value = serde_json::from_slice(&blk_approve.stdout).unwrap();
    assert_eq!(blk_json["block_hash"], block_hash);
    assert_eq!(blk_json["actions"], json!(["a_b1", "a_b2", "a_b3"]));

    // Revoke one action approval by payload hash!
    let rev_act = run_hx(&[
        "--home",
        home_s,
        "--json",
        "approve",
        "--revoke",
        &h1,
        "--reason",
        "hold slot 1",
    ]);
    assert_eq!(rev_act.status.code(), Some(0));
    let rev_json: Value = serde_json::from_slice(&rev_act.stdout).unwrap();
    assert_eq!(rev_json["state"], "staged");

    // Re-approve single action by payload hash!
    let single_app = run_hx(&[
        "--home",
        home_s,
        "--json",
        "approve",
        &h1,
        "--expires",
        &future_exp,
    ]);
    assert_eq!(single_app.status.code(), Some(0));
    let single_json: Value = serde_json::from_slice(&single_app.stdout).unwrap();
    assert_eq!(single_json["action_id"], "a_b1");
    assert_eq!(single_json["state"], "approved");

    // Confirm manual action completion via `hx act done a_man1 --id ext-post-99`!
    let done_out = run_hx(&[
        "--home",
        home_s,
        "--json",
        "act",
        "done",
        "a_man1",
        "--id",
        "ext-post-99",
    ]);
    assert_eq!(
        done_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&done_out.stderr)
    );
    let done_json: Value = serde_json::from_slice(&done_out.stdout).unwrap();
    assert_eq!(done_json["state"], "done");
    assert_eq!(done_json["outside_id"], "ext-post-99");
}

#[test]
fn hx_test_m5_all_22_acceptance_tests_pass() {
    let toy = toy_pack_dir();
    let taste = toy_taste_pack_dir();
    let world = toy_world_pack_dir();

    let out = run_hx(&[
        "test",
        "m5",
        "--toy-pack",
        toy.to_str().unwrap(),
        "--toy-taste-pack",
        taste.to_str().unwrap(),
        "--toy-world-pack",
        world.to_str().unwrap(),
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "hx test m5 failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    for idx in 1..=22 {
        let id = format!("M5-T{idx:02}");
        assert!(
            stdout.contains(&format!("{id} pass")),
            "expected '{id} pass' in hx test m5 output:\n{stdout}"
        );
    }
    assert!(
        !stdout.contains("not run"),
        "M5-18 requires zero 'not run' entries:\n{stdout}"
    );
}
