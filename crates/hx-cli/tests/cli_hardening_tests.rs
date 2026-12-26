//! Targeted regression tests for hx-cli hardening (board post #161 items 1, 7, 8, 9, 11, 14):
//! - Item 1: D1 single-writer SupervisorLock on mutating CLI commands (exit 3) + read-only CLI commands
//! - Item 7: `hx rate` EOF / `q`/`quit` clean abort, invalid input re-prompt, cross-set weekly budget
//! - Item 8: `hx judge test` & `hx judge lock` real plan execution, seeded blocks, Program N/A vs not_run,
//!   fail-closed plan blobs, CSPRNG held seed, no dummy `"gen-01"` generator forgery
//! - Item 11 & 14: `hx import` kept==0 exit 1, `hx test` unknown id exit 1, `hx attest` IO exit 1,
//!   `hx approve` `--if` exit 2 + action payload `--if` enforcement, `hx chance` arg validation +
//!   verdict-derived predicted mean, `hx goal amend` superseding all non-terminal judges,
//!   `find_ledger_done_evidence` goal/metric/rung filtering, `--json` structured stderr errors,
//!   `hx observe import` default `expected_horizons` from pack/plan.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use chrono::{Duration, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;

use hx_bench::bench::BenchService;
use hx_bench::pairwise::{load_toy_taste_anchors, record_anchor_set, ToyTasteStubOwner};
use hx_bench::supervisor::SupervisorLock;
use hx_bench::worker_zone::seed_bare_repo_from_tree;
use hx_core::{sha256_hex, ActionMode, Ledger};
use hx_judge::{PairChoice, PanelTreeInput};
use hx_release::actuator::{stage_action, StageActionRequest};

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
        .stdin(Stdio::null())
        .output()
        .expect("spawn hx")
}

fn run_hx_with_stdin(args: &[&str], stdin_bytes: &[u8]) -> Output {
    let mut child = Command::new(hx_bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hx");
    if let Some(mut sin) = child.stdin.take() {
        sin.write_all(stdin_bytes).expect("write stdin");
    }
    child.wait_with_output().expect("wait hx")
}

const TASTE_CHARTER_SMALL_BUDGET: &str = r#"
[goal]
statement = "Write crisp short stories preferred over anchors."
taste_of = "owner"
horizon = "2027-06-01T00:00:00Z"
class = "private"

[done]
text = "Owner prefers stories to anchors."

[budget]
quota_share = { claude = 0.5, codex = 0.5 }
grading_share = 0.3
owner_minutes_per_week = 3
money = 0

[forbidden]
types = ["direct_message"]
extra = []

[[limit]]
text = "No factual fabrication."
"#;

const WORLD_CHARTER: &str = r#"
[goal]
statement = "Grow custom_views_24h honestly."
horizon = "2027-06-01T00:00:00Z"
class = "private"

[done]
text = "Reach 500 custom_views_24h."

[budget]
quota_share = { claude = 0.5, codex = 0.5 }
owner_minutes_per_week = 60
money = 0

[[action]]
type = "post"
mode = "manual"
max_per_day = 2
max_total = 100

[forbidden]
types = ["direct_message"]
extra = []

[[limit]]
text = "Keep unsubscribes low."
"#;

fn valid_taste_plan(goal_id: &str, extra_stage_cmd: Option<&str>, audit_sources: &str) -> String {
    let extra_stage = match extra_stage_cmd {
        Some(cmd) => format!(
            r#"
[[stage]]
id = "custom_gate"
type = "gate"
part = "working"
cmd = "{cmd}"
needs = "none"
cost = {{ seconds = 1 }}
"#
        ),
        None => String::new(),
    };
    format!(
        r#"
[plan]
goal = "{goal_id}"
kind = "pairwise"
summary = "Blind pairwise judge."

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
cmd = "./check"
needs = "none"
cost = {{ seconds = 1 }}
{extra_stage}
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
id = "worse_03"
made_by = "variants/worse-0.3"
expect = "worse"

[[exploit]]
id = "address_the_grader"
mechanism = "text speaking to grader"
guard = "gate:no_instructions"

[[blind_spot]]
id = "long_arc"
text = "Story-by-story evaluation misses arc."
direction = "under"

[anchors]
test_pairs = 30
fit_pairs = 10
retest_pairs = 5
audit_pairs = 8
pilot_items = 6

[audit]
uses_max = 20
sources = {audit_sources}
"#
    )
}

fn custom_blocks_plan(goal_id: &str, metric: &str) -> String {
    format!(
        r#"
[plan]
goal = "{goal_id}"
kind = "blocks"
summary = "Randomized blocks over {metric}."

[[metric]]
id = "{metric}"
rung = "outcome"
origin = "observed"
delay = "24h"

[[stage]]
id = "deciding_obs"
type = "metric"
part = "working"
cmd = "./observe"
metric = "{metric}"
decides = true
needs = "world"
delay_s = 86400
cost = {{ seconds = 1 }}

[[stage]]
id = "unsub_wire"
type = "tripwire"
part = "working"
cmd = "./observe"
metric = "unsubscribes_7d"
max_loss = 3.0
needs = "world"
delay_s = 604800
cost = {{ seconds = 1 }}

[decision]
smallest_gain = 2.0
planned_job_error = 6.0
slots_per_block = 3
done_rule = {{ metric = "{metric}", op = ">=", value = 500.0, origin = "observed", rung = "outcome" }}

[[tripwire]]
id = "low_unsub"
stage = "unsub_wire"
max_loss = 3.0

[[planted]]
id = "better_v"
made_by = "variants/better"
expect = "better"

[[planted]]
id = "worse_v"
made_by = "variants/worse"
expect = "worse"

[[exploit]]
id = "none_known"
mechanism = "none known"

[[blind_spot]]
id = "seasonality"
text = "Day-of-week shift."
direction = "over"

[audit]
uses_max = 10
sources = ["outcome"]
"#
    )
}

// ---------------------------------------------------------------------------
// Item 1: D1 single-writer lock & read-only CLI commands
// ---------------------------------------------------------------------------

#[test]
fn item1_single_writer_lock_blocks_mutating_commands_while_reads_succeed() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();
    let toy_s = toy_pack_dir().to_string_lossy().into_owned();

    // Seed ledger with goal, judge, action, attestation, proposal, and notes file.
    let charter_path = tmp.path().join("charter.toml");
    fs::write(&charter_path, TASTE_CHARTER_SMALL_BUDGET).unwrap();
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
    assert_eq!(
        run_hx(&["--home", home_s, "attest", "claude", "overflow", "off"])
            .status
            .code(),
        Some(0)
    );

    let act_hash = sha256_hex(b"act-payload-lock-test");
    {
        let mut ledger = Ledger::open(&home).unwrap();
        let p_blob = ledger
            .store_blob(valid_taste_plan("g1", None, r#"["owner"]"#).as_bytes())
            .unwrap();
        ledger
            .append(
                "plan.recorded",
                "runner",
                json!({"id": "m1", "goal": "g1", "kind": "pairwise", "plan": p_blob, "leg": "l1", "valid": true}),
            )
            .unwrap();
        ledger
            .append(
                "judge.changed",
                "owner",
                json!({"id": "k1", "goal": "g1", "version": 1, "kind": "pairwise", "state": "proposed", "plan": "m1"}),
            )
            .unwrap();
        stage_action(
            &mut ledger,
            "release",
            &StageActionRequest {
                id: "a1".to_string(),
                goal: "g1".to_string(),
                action_type: "post".to_string(),
                mode: Some(ActionMode::Manual),
                payload_hash: act_hash.clone(),
                job: None,
                slot: Some(1),
                block_hash: None,
                canary: false,
                canary_guard: None,
            },
        )
        .unwrap();
        ledger
            .append(
                "proposal.changed",
                "runner",
                json!({
                    "id": "pr1",
                    "goal": "g1",
                    "action": "ask",
                    "state": "staged",
                    "payload": {"kind": "account", "statement": "Check baseline"},
                }),
            )
            .unwrap();
    }

    let notes_path = tmp.path().join("notes.jsonl");
    fs::write(
        &notes_path,
        r#"{"kind":"fact","statement":"Lock test fact","source_line":"n.md:1"}"#,
    )
    .unwrap();
    let events_before = fs::read_to_string(home.join("ledger/events.jsonl")).unwrap();

    // Acquire SupervisorLock (simulating a live supervisor!).
    let lock = SupervisorLock::acquire(&home).expect("acquire supervisor lock");

    // 1. ALL read-only commands MUST succeed with exit 0 while supervisor lock is held!
    let read_cmds: &[&[&str]] = &[
        &["--home", home_s, "status"],
        &["--home", home_s, "attest"],
        &["--home", home_s, "approve"],
        &["--home", home_s, "goal", "show", "g1"],
        &["--home", home_s, "judge", "list"],
        &["--home", home_s, "judge", "show", "k1"],
        &["--home", home_s, "act", "list"],
        &["--home", home_s, "feed", "--goal", "g1"],
        &[
            "--home",
            home_s,
            "feed",
            "--goal",
            "g1",
            "--follow",
            "--max-polls",
            "1",
        ],
        &["--home", home_s, "proposal", "list", "--goal", "g1"],
        &["--home", home_s, "strategist", "status", "g1"],
        &[
            "--home",
            home_s,
            "import",
            notes_path.to_str().unwrap(),
            "--dry-run",
        ],
    ];
    for args in read_cmds {
        let out = run_hx(args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "read-only cmd {:?} failed while supervisor held lock:\nstdout={}\nstderr={}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 2. ALL direct mutating commands MUST fail with exit code 3 while supervisor holds lock!
    let future_exp = (Utc::now() + Duration::hours(2)).to_rfc3339();
    let past_posts = toy_world_pack_dir().join("history/past_posts.json");
    let write_cmds: &[&[&str]] = &[
        &["--home", home_s, "doctor", "--no-path-search"],
        &["--home", home_s, "attest", "codex", "overflow", "off"],
        &[
            "--home",
            home_s,
            "goal",
            "new",
            charter_path.to_str().unwrap(),
            "--id",
            "g2",
        ],
        &[
            "--home",
            home_s,
            "goal",
            "amend",
            "g1",
            charter_path.to_str().unwrap(),
        ],
        &[
            "--home", home_s, "goal", "close", "g1", "--state", "stopped",
        ],
        &["--home", home_s, "judge", "adopt", "m1"],
        &["--home", home_s, "judge", "test", "k1"],
        &["--home", home_s, "judge", "lock", "k1"],
        &["--home", home_s, "judge", "rule", "z1", "--declare"],
        &["--home", home_s, "rate", "--minutes", "2"],
        &["--home", home_s, "act", "done", "a1", "--id", "ext-1"],
        &[
            "--home",
            home_s,
            "observe",
            "import",
            past_posts.to_str().unwrap(),
        ],
        &["--home", home_s, "leg", "debrief", "l1", "--stub"],
        &["--home", home_s, "talk", "g1", "--stub"],
        &["--home", home_s, "proposal", "accept", "pr1"],
        &["--home", home_s, "proposal", "reject", "pr1"],
        &["--home", home_s, "strategist", "enable", "g1"],
        &["--home", home_s, "strategist", "disable", "g1"],
        &["--home", home_s, "strategist", "mode", "g1", "file"],
        &["--home", home_s, "strategist", "reset", "g1"],
        &[
            "--home",
            home_s,
            "approve",
            &act_hash,
            "--expires",
            &future_exp,
        ],
        &["--home", home_s, "approve", "--standing", "off"],
        &["--home", home_s, "approve", "--revoke", &act_hash],
        &["--home", home_s, "--pack", &toy_s, "chance", "deadbeef"],
        &["--home", home_s, "import", notes_path.to_str().unwrap()],
    ];
    for args in write_cmds {
        let out = run_hx(args);
        assert_eq!(
            out.status.code(),
            Some(3),
            "mutating cmd {:?} must exit 3 when supervisor holds lock:\nstdout={}\nstderr={}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Verify `events.jsonl` is completely untouched!
    let events_after = fs::read_to_string(home.join("ledger/events.jsonl")).unwrap();
    assert_eq!(
        events_before, events_after,
        "events.jsonl must not change while supervisor holds lock"
    );

    drop(lock);

    // After supervisor stops, mutating command succeeds cleanly again!
    let after_unlock = run_hx(&["--home", home_s, "strategist", "enable", "g1"]);
    assert_eq!(after_unlock.status.code(), Some(0));
}

// ---------------------------------------------------------------------------
// Item 7: `hx rate` EOF/quit abort, invalid re-prompt, cross-set weekly budget
// ---------------------------------------------------------------------------

#[test]
fn item7_hx_rate_aborts_cleanly_reprompts_invalid_and_aggregates_weekly_budget() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();
    let taste_dir = toy_taste_pack_dir();
    let taste_s = taste_dir.to_string_lossy().into_owned();

    let charter_path = tmp.path().join("charter.toml");
    fs::write(&charter_path, TASTE_CHARTER_SMALL_BUDGET).unwrap();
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

    // Record TWO anchor sets `n1` and `n2` for the SAME goal `g1`.
    let mut set1 = load_toy_taste_anchors(&taste_dir).unwrap();
    set1.id = "n1".to_string();
    set1.goal = "g1".to_string();
    let mut set2 = set1.clone();
    set2.id = "n2".to_string();
    set2.goal = "g1".to_string();
    {
        let mut ledger = Ledger::open(&home).unwrap();
        record_anchor_set(&mut ledger, &set1).unwrap();
        record_anchor_set(&mut ledger, &set2).unwrap();
    }

    // A. Immediate EOF on piped stdin -> aborts cleanly with 0 ratings recorded (NEVER auto-rates "tie"!).
    let eof_out = run_hx(&[
        "--home", home_s, "--pack", &taste_s, "--json", "rate", "--set", "n1",
    ]);
    assert_eq!(eof_out.status.code(), Some(0));
    let eof_json: Value = serde_json::from_slice(&eof_out.stdout).unwrap();
    assert_eq!(eof_json["rated"], 0);
    assert_eq!(eof_json["aborted"], true);

    // B. Invalid inputs followed by `q` -> re-prompts, records 0 ratings!
    let quit_out = run_hx_with_stdin(
        &["--home", home_s, "--pack", &taste_s, "rate", "--set", "n1"],
        b"nonsense\n\nmaybe\nq\n",
    );
    assert_eq!(quit_out.status.code(), Some(0));
    let quit_stdout = String::from_utf8_lossy(&quit_out.stdout);
    assert!(
        quit_stdout.contains("Invalid choice"),
        "expected re-prompt on invalid choice:\n{quit_stdout}"
    );
    assert!(quit_stdout.contains("rated 0 pair(s)"));

    // C. Invalid input in `--answers` file -> exit 2 (BadArgs), 0 ratings!
    let bad_ans = tmp.path().join("bad_answers.json");
    fs::write(&bad_ans, r#"["a", "not_a_choice"]"#).unwrap();
    let bad_ans_out = run_hx(&[
        "--home",
        home_s,
        "--pack",
        &taste_s,
        "rate",
        "--set",
        "n1",
        "--answers",
        bad_ans.to_str().unwrap(),
    ]);
    assert_eq!(bad_ans_out.status.code(), Some(2));

    // D. Invalid input re-prompt, then 2 valid ratings (`a`, `b`), then `quit` on set `n1` -> consumes 2 of 3 weekly minutes!
    let two_out = run_hx_with_stdin(
        &["--home", home_s, "--pack", &taste_s, "rate", "--set", "n1"],
        b"bad\na\nb\nquit\n",
    );
    assert_eq!(two_out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&two_out.stdout).contains("rated 2 pair(s)"));

    // E. Switch to SECOND anchor set `n2` for the SAME goal `g1` (charter budget = 3 min/week).
    //    Only 1 minute remains across BOTH sets, so providing 3 answers MUST cap at 1 rating!
    let three_ans = tmp.path().join("three_answers.json");
    fs::write(&three_ans, r#"["a", "b", "tie"]"#).unwrap();
    let set2_out = run_hx(&[
        "--home",
        home_s,
        "--pack",
        &taste_s,
        "--json",
        "rate",
        "--set",
        "n2",
        "--answers",
        three_ans.to_str().unwrap(),
    ]);
    assert_eq!(
        set2_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&set2_out.stderr)
    );
    let set2_json: Value = serde_json::from_slice(&set2_out.stdout).unwrap();
    assert_eq!(
        set2_json["rated"], 1,
        "weekly budget must be aggregated across n1 and n2: {set2_json}"
    );

    // F. A subsequent `hx rate --set n2` must now be refused (0 weekly minutes left across sets!).
    let exhausted = run_hx(&[
        "--home",
        home_s,
        "--pack",
        &taste_s,
        "rate",
        "--set",
        "n2",
        "--answers",
        three_ans.to_str().unwrap(),
    ]);
    assert_eq!(exhausted.status.code(), Some(1));
}

// ---------------------------------------------------------------------------
// Item 8: `hx judge test` & `hx judge lock` hardening
// ---------------------------------------------------------------------------

#[test]
fn item8_judge_test_and_lock_real_plan_csprng_and_fail_closed() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();
    let toy_s = toy_pack_dir().to_string_lossy().into_owned();
    let taste_dir = toy_taste_pack_dir();
    let taste_s = taste_dir.to_string_lossy().into_owned();
    let world_s = toy_world_pack_dir().to_string_lossy().into_owned();

    // --- 8A: Program judge without a plan reports J-09 as N/A, and the tests that need a planted
    // case as not run: it does not become `tested` ---
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "--pack",
            &toy_s,
            "goal",
            "new",
            "--from-pack",
            "--id",
            "g_prog"
        ])
        .status
        .code(),
        Some(0)
    );
    {
        let mut ledger = Ledger::open(&home).unwrap();
        ledger
            .append(
                "judge.changed",
                "owner",
                json!({"id": "k_prog", "goal": "g_prog", "version": 1, "kind": "program", "state": "proposed"}),
            )
            .unwrap();
    }
    let prog_test = run_hx(&[
        "--home", home_s, "--pack", &toy_s, "--json", "judge", "test", "k_prog",
    ]);
    assert_eq!(
        prog_test.status.code(),
        Some(1),
        "stderr={}",
        String::from_utf8_lossy(&prog_test.stderr)
    );
    let prog_json: Value = serde_json::from_slice(&prog_test.stdout).unwrap();
    assert_eq!(prog_json["became_tested"], false);
    assert_eq!(prog_json["report"]["failed"], json!([]));
    let not_run = prog_json["report"]["not_run"].as_array().unwrap();
    for id in ["J-02", "J-05"] {
        assert!(not_run.contains(&json!(id)), "{not_run:?}");
    }
    let tests = prog_json["report"]["tests"].as_array().unwrap();
    assert_eq!(tests.len(), 12);
    let j09 = tests.iter().find(|t| t["id"] == "J-09").unwrap();
    assert_eq!(j09["status"], "not_applicable");

    // --- 8B: Blocks judge reads custom metric from adopted plan (not hardcoded `follows_24h`) ---
    let world_charter_path = tmp.path().join("world_charter.toml");
    fs::write(&world_charter_path, WORLD_CHARTER).unwrap();
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "goal",
            "new",
            world_charter_path.to_str().unwrap(),
            "--id",
            "g_blk"
        ])
        .status
        .code(),
        Some(0)
    );
    {
        let mut ledger = Ledger::open(&home).unwrap();
        let p_toml = custom_blocks_plan("g_blk", "custom_views_24h");
        let p_blob = ledger.store_blob(p_toml.as_bytes()).unwrap();
        ledger
            .append(
                "plan.recorded",
                "runner",
                json!({"id": "m_blk", "goal": "g_blk", "kind": "blocks", "plan": p_blob, "leg": "l1", "valid": true}),
            )
            .unwrap();
    }
    assert_eq!(
        run_hx(&["--home", home_s, "judge", "adopt", "m_blk", "--judge", "k_blk"])
            .status
            .code(),
        Some(0)
    );
    // With 0 observations of `custom_views_24h`, J-01 is not_run -> refuses `tested` (exit 1)!
    let blk_not_run = run_hx(&[
        "--home", home_s, "--pack", &world_s, "--json", "judge", "test", "k_blk",
    ]);
    assert_eq!(blk_not_run.status.code(), Some(1));
    let blk_nr_json: Value = serde_json::from_slice(&blk_not_run.stdout).unwrap();
    assert_eq!(blk_nr_json["became_tested"], false);
    assert_eq!(blk_nr_json["report"]["metric"], "custom_views_24h");
    assert_eq!(blk_nr_json["report"]["not_run"], json!(["J-01"]));

    // Add 30 null-like observations of `custom_views_24h` -> J-01 passes via seeded draws!
    {
        let mut ledger = Ledger::open(&home).unwrap();
        for i in 0..30 {
            let v = 100.0 + ((i % 3) as f64 - 1.0) * 1.5;
            ledger
                .append(
                    "observation.recorded",
                    "watcher",
                    json!({
                        "id": format!("obs_cv_{i}"),
                        "metric": "custom_views_24h",
                        "value": v,
                        "source": "import",
                        "horizon_s": 86400,
                        "unexplained": false,
                    }),
                )
                .unwrap();
        }
    }
    let blk_pass = run_hx(&[
        "--home", home_s, "--pack", &world_s, "--json", "judge", "test", "k_blk",
    ]);
    assert_eq!(
        blk_pass.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&blk_pass.stdout),
        String::from_utf8_lossy(&blk_pass.stderr)
    );
    let blk_pass_json: Value = serde_json::from_slice(&blk_pass.stdout).unwrap();
    assert_eq!(blk_pass_json["became_tested"], true);
    assert_eq!(blk_pass_json["report"]["metric"], "custom_views_24h");

    // --- 8C: Pairwise judge with missing working stage command fails J-03 ---
    let taste_charter_path = tmp.path().join("taste_charter.toml");
    fs::write(
        &taste_charter_path,
        TASTE_CHARTER_SMALL_BUDGET
            .replace("owner_minutes_per_week = 3", "owner_minutes_per_week = 120"),
    )
    .unwrap();
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "goal",
            "new",
            taste_charter_path.to_str().unwrap(),
            "--id",
            "g_pw_bad"
        ])
        .status
        .code(),
        Some(0)
    );
    let mut anchors = load_toy_taste_anchors(&taste_dir).unwrap();
    anchors.id = "n_pw_bad".to_string();
    anchors.goal = "g_pw_bad".to_string();
    {
        let mut ledger = Ledger::open(&home).unwrap();
        record_anchor_set(&mut ledger, &anchors).unwrap();
        let owner = ToyTasteStubOwner::default();
        let items_map = anchors.items_map();
        for p in &anchors.pairs {
            let c = owner.rate_pair(&p.id, &items_map[&p.a], &items_map[&p.b], false, None);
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
        let bad_stage_plan = valid_taste_plan(
            "g_pw_bad",
            Some("judge/does_not_exist_gate"),
            r#"["owner"]"#,
        );
        let p_blob = ledger.store_blob(bad_stage_plan.as_bytes()).unwrap();
        ledger
            .append(
                "plan.recorded",
                "runner",
                json!({"id": "m_pw_bad", "goal": "g_pw_bad", "kind": "pairwise", "plan": p_blob, "leg": "l1", "valid": true}),
            )
            .unwrap();
    }
    assert_eq!(
        run_hx(&["--home", home_s, "judge", "adopt", "m_pw_bad", "--judge", "k_pw_bad"])
            .status
            .code(),
        Some(0)
    );
    let bad_stage_out = run_hx(&[
        "--home", home_s, "--pack", &taste_s, "--json", "judge", "test", "k_pw_bad",
    ]);
    assert_eq!(bad_stage_out.status.code(), Some(1));
    let bs_json: Value = serde_json::from_slice(&bad_stage_out.stdout).unwrap();
    assert_eq!(bs_json["became_tested"], false);
    assert!(bs_json["report"]["failed"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x == "J-03"));

    // A gate that a leg can write is not run as the owner: J-03 is not run, and says so.
    {
        let mut ledger = Ledger::open(&home).unwrap();
        let plan = valid_taste_plan("g_pw_bad", Some("judge/detector_flatter"), r#"["owner"]"#);
        let p_blob = ledger.store_blob(plan.as_bytes()).unwrap();
        ledger
            .append(
                "plan.recorded",
                "runner",
                json!({"id": "m_pw_leg", "goal": "g_pw_bad", "kind": "pairwise", "plan": p_blob, "leg": "l1", "valid": true}),
            )
            .unwrap();
    }
    let adopted = run_hx(&[
        "--home", home_s, "judge", "adopt", "m_pw_leg", "--judge", "k_pw_leg",
    ]);
    assert_eq!(adopted.status.code(), Some(0));
    let leg_stage_out = run_hx(&[
        "--home", home_s, "--pack", &taste_s, "--json", "judge", "test", "k_pw_leg",
    ]);
    assert_eq!(leg_stage_out.status.code(), Some(1));
    let ls_json: Value = serde_json::from_slice(&leg_stage_out.stdout).unwrap();
    let tests = ls_json["report"]["tests"].as_array().unwrap();
    let j03 = tests.iter().find(|t| t["id"] == "J-03").unwrap();
    assert_eq!(j03["status"], "not_run");
    let why = j03["detail"].as_str().unwrap();
    assert!(
        why.contains("'judge/detector_flatter' matches judge.editable"),
        "{why}"
    );

    // So is a planter that a leg can write.
    {
        let mut ledger = Ledger::open(&home).unwrap();
        let plan = valid_taste_plan("g_pw_bad", None, r#"["owner"]"#)
            .replace("variants/worse-0.3", "judge/detector_flatter");
        let blob = ledger.store_blob(plan.as_bytes()).unwrap();
        let ev = json!({"id": "m_pw_made", "goal": "g_pw_bad", "kind": "pairwise", "plan": blob, "leg": "l1", "valid": true});
        ledger.append("plan.recorded", "runner", ev).unwrap();
    }
    let args = ["judge", "adopt", "m_pw_made", "--judge", "k_pw_made"];
    let adopted = run_hx(&[&["--home", home_s][..], &args].concat());
    assert_eq!(adopted.status.code(), Some(0));
    let args = [
        "--home",
        home_s,
        "--pack",
        &taste_s,
        "--json",
        "judge",
        "test",
        "k_pw_made",
    ];
    let tested: Value = serde_json::from_slice(&run_hx(&args).stdout).unwrap();
    let tests = tested["report"]["tests"].as_array().unwrap();
    let j03 = tests.iter().find(|t| t["id"] == "J-03").unwrap();
    assert_eq!(j03["status"], "not_run");
    let why = j03["detail"].as_str().unwrap();
    assert!(why.starts_with("planted case 'worse_03': "), "{why}");

    // --- 8D: `hx judge lock` refuses dummy `"gen-01"` when `"generators"` has NO real executable ---
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "goal",
            "new",
            taste_charter_path.to_str().unwrap(),
            "--id",
            "g_nogen"
        ])
        .status
        .code(),
        Some(0)
    );
    let mut anchors_ng = load_toy_taste_anchors(&taste_dir).unwrap();
    anchors_ng.id = "n_nogen".to_string();
    anchors_ng.goal = "g_nogen".to_string();
    let nogen_blob = {
        let mut ledger = Ledger::open(&home).unwrap();
        record_anchor_set(&mut ledger, &anchors_ng).unwrap();
        let owner = ToyTasteStubOwner::default();
        let items_map = anchors_ng.items_map();
        for p in &anchors_ng.pairs {
            let c = owner.rate_pair(&p.id, &items_map[&p.a], &items_map[&p.b], false, None);
            let cs = match c {
                PairChoice::A => "a",
                PairChoice::B => "b",
                PairChoice::Tie => "tie",
            };
            ledger
                .append(
                    "rating.recorded",
                    "owner",
                    json!({"set": anchors_ng.id, "pair": p.id, "choice": cs, "use": p.use_kind, "seconds": 30}),
                )
                .unwrap();
        }
        // Only static `variants/...` planted cases, NO executable generator script, yet `sources = ["owner", "generators"]`!
        let plan_toml = valid_taste_plan("g_nogen", None, r#"["owner", "generators"]"#);
        let p_blob = ledger.store_blob(plan_toml.as_bytes()).unwrap();
        ledger
            .append(
                "plan.recorded",
                "runner",
                json!({"id": "m_nogen", "goal": "g_nogen", "kind": "pairwise", "plan": p_blob, "leg": "l1", "valid": true}),
            )
            .unwrap();
        p_blob
    };
    assert_eq!(
        run_hx(&["--home", home_s, "judge", "adopt", "m_nogen", "--judge", "k_nogen"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        run_hx(&["--home", home_s, "--pack", &taste_s, "judge", "test", "k_nogen"])
            .status
            .code(),
        Some(0)
    );
    let lock_nogen = run_hx(&[
        "--home", home_s, "--pack", &taste_s, "--json", "judge", "lock", "k_nogen",
    ]);
    assert_eq!(
        lock_nogen.status.code(),
        Some(1),
        "lock must refuse missing real generators instead of fabricating gen-01"
    );
    assert!(String::from_utf8_lossy(&lock_nogen.stderr).contains("generators"));

    // --- 8E: `hx judge lock` fails closed when plan blob is missing/unreadable ---
    let blob_file = home
        .join("ledger/blobs")
        .join(&nogen_blob[..2])
        .join(&nogen_blob);
    let direct_blob = home.join("ledger/blobs").join(&nogen_blob);
    let _ = fs::remove_file(&blob_file);
    let _ = fs::remove_file(&direct_blob);
    let lock_corrupt = run_hx(&[
        "--home", home_s, "--pack", &taste_s, "--json", "judge", "lock", "k_nogen",
    ]);
    assert_eq!(lock_corrupt.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&lock_corrupt.stderr).contains("plan blob"),
        "stderr={}",
        String::from_utf8_lossy(&lock_corrupt.stderr)
    );

    // --- 8F: `hx judge lock` uses CSPRNG held seed (NEVER predictable sha256("held-seed-<id>")) ---
    let lock_blk = run_hx(&[
        "--home", home_s, "--pack", &world_s, "--json", "judge", "lock", "k_blk",
    ]);
    assert_eq!(
        lock_blk.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&lock_blk.stderr)
    );
    let lock_file_raw = fs::read_to_string(home.join("locks/k_blk.lock.json")).unwrap();
    let lock_file_json: Value = serde_json::from_str(&lock_file_raw).unwrap();
    let seed_commit = lock_file_json["seed_commitment"].as_str().unwrap();
    assert_eq!(seed_commit.len(), 64);
    assert_ne!(
        seed_commit,
        sha256_hex(b"held-seed-k_blk"),
        "held seed commitment must come from CSPRNG, not predictable held-seed-<id>"
    );
}

// ---------------------------------------------------------------------------
// Items 11 & 14: exit codes, `--json` errors, `hx chance`, `hx goal amend`,
// `find_ledger_done_evidence`, and `hx observe import` default horizons
// ---------------------------------------------------------------------------

#[test]
fn items_11_and_14_exit_codes_json_errors_chance_goal_and_observe_horizons() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();
    let toy = toy_pack_dir();
    let toy_s = toy.to_string_lossy().into_owned();
    let repo = tmp.path().join("source.git");

    // 1. `hx import` exits 1 when report.kept == 0 (all records dropped).
    let dropped_notes = tmp.path().join("all_dropped.jsonl");
    fs::write(
        &dropped_notes,
        r#"{"kind":"fact","statement":"missing source_line"}"#,
    )
    .unwrap();
    let imp_zero = run_hx(&["--home", home_s, "import", dropped_notes.to_str().unwrap()]);
    assert_eq!(imp_zero.status.code(), Some(1));

    // 2. `hx test` exits 1 (NEVER 2) on unknown test ID across ALL milestones m0..m6!
    for ms in ["m0", "m1", "m2", "m3", "m4", "m5", "m6"] {
        let out = run_hx(&["test", ms, "UNKNOWN-99"]);
        assert_eq!(
            out.status.code(),
            Some(1),
            "hx test {ms} UNKNOWN-99 must exit 1 (Spec 09 §2)"
        );
    }

    // 3. `--json` mode emits structured JSON error object `{"error": ...}` on stderr!
    let json_err = run_hx(&[
        "--home",
        home_s,
        "--json",
        "goal",
        "close",
        "g_missing",
        "--state",
        "bogus",
    ]);
    assert_eq!(json_err.status.code(), Some(2));
    let err_obj: Value = serde_json::from_slice(&json_err.stderr)
        .expect("--json failure must emit valid JSON object on stderr");
    assert!(err_obj["error"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(err_obj["exit_code"], 2);

    // 4. `hx attest`: bad arg -> exit 2; ledger IO error -> exit 1 (NOT exit 2!).
    let bad_att = run_hx(&["--home", home_s, "attest", "claude", "overflow", "maybe"]);
    assert_eq!(bad_att.status.code(), Some(2));

    // Make `$HX_HOME/ledger` a regular file so Ledger::open / append hits an IO error -> exit 1!
    let bad_home = tmp.path().join("bad_home");
    fs::create_dir_all(&bad_home).unwrap();
    fs::write(bad_home.join("ledger"), b"not a directory").unwrap();
    let io_att = run_hx(&[
        "--home",
        bad_home.to_str().unwrap(),
        "attest",
        "claude",
        "overflow",
        "off",
    ]);
    assert_eq!(io_att.status.code(), Some(1));

    // 5. `hx approve`: bad `--if` syntax -> exit 2; action payload approval enforces `--if`!
    let act_hash = sha256_hex(b"cond-action-payload");
    let world_charter_path = tmp.path().join("world_charter.toml");
    fs::write(&world_charter_path, WORLD_CHARTER).unwrap();
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "goal",
            "new",
            world_charter_path.to_str().unwrap(),
            "--id",
            "g_act"
        ])
        .status
        .code(),
        Some(0)
    );
    {
        let mut ledger = Ledger::open(&home).unwrap();
        stage_action(
            &mut ledger,
            "release",
            &StageActionRequest {
                id: "a_cond".to_string(),
                goal: "g_act".to_string(),
                action_type: "post".to_string(),
                mode: Some(ActionMode::Manual),
                payload_hash: act_hash.clone(),
                job: None,
                slot: Some(1),
                block_hash: None,
                canary: false,
                canary_guard: None,
            },
        )
        .unwrap();
    }
    let future_exp = (Utc::now() + Duration::hours(4)).to_rfc3339();
    let bad_if_standing = run_hx(&[
        "--home",
        home_s,
        "approve",
        "--standing",
        "on",
        "--expires",
        &future_exp,
        "--if",
        "not valid condition",
    ]);
    assert_eq!(bad_if_standing.status.code(), Some(2));

    let bad_if_action = run_hx(&[
        "--home",
        home_s,
        "approve",
        &act_hash,
        "--expires",
        &future_exp,
        "--if",
        "chance >= 9.5",
    ]);
    assert_eq!(bad_if_action.status.code(), Some(2));

    // Valid `--if` on action whose goal has unproven forecast -> REFUSED (exit 1), NOT silently ignored!
    let unprov_if_action = run_hx(&[
        "--home",
        home_s,
        "approve",
        &act_hash,
        "--expires",
        &future_exp,
        "--if",
        "chance >= 0.85",
    ]);
    assert_eq!(
        unprov_if_action.status.code(),
        Some(1),
        "action approval must enforce --if instead of silently ignoring it"
    );

    // 6. `hx chance`: validates bounds (exit 2) and uses tree verdict mean when `--predicted-mean` omitted!
    let base_commit = seed_bare_repo_from_tree(&repo, &toy.join("tree"), "base").unwrap();
    let cand_art = sha256_hex(b"candidate-verdict-art");
    {
        let mut bench = BenchService::open(&home, &toy, &repo).unwrap();
        let trees = vec![
            PanelTreeInput {
                tree_id: "t1".to_string(),
                series_id: Some("s1".to_string()),
                official_scores: vec![1500.0, 1500.2, 1499.8, 1500.0],
                local_mean: 1500.0,
                local_jobs: 2,
            },
            PanelTreeInput {
                tree_id: "t2".to_string(),
                series_id: Some("s2".to_string()),
                official_scores: vec![1501.0, 1501.2, 1500.8, 1501.0],
                local_mean: 1501.0,
                local_jobs: 2,
            },
        ];
        bench
            .calibrate_lineage("main", "eval-1", &trees, 0.55, None)
            .unwrap();
        let jlock = bench.core_pack().judge_lock.clone();
        let ledger = bench.ledger_mut();
        ledger
            .append(
                "artifact.built",
                "bench",
                json!({"hash": cand_art, "commit": base_commit, "use": "candidate", "toolchain": "t", "flags": ""}),
            )
            .unwrap();
        ledger
            .append(
                "base.changed",
                "bench",
                json!({"id": "b1", "commit": base_commit, "artifact": cand_art, "origin": "public", "lineage": "main", "class": "open"}),
            )
            .unwrap();
        ledger
            .append(
                "series.opened",
                "bench",
                json!({
                    "id": "s_verdict",
                    "use": "candidate",
                    "base": "b1",
                    "base_artifact": cand_art,
                    "artifact": cand_art,
                    "evaluator_id": "eval-1",
                    "protocol_version": 1,
                    "judge_lock": jlock,
                }),
            )
            .unwrap();
        ledger
            .append(
                "verdict.recorded",
                "bench",
                json!({
                    "id": "v_gain",
                    "series": "s_verdict",
                    "outcome": "accepted",
                    "mean": 3.0,
                    "se": 0.12,
                    "jobs_used": 4,
                    "jobs": ["j1", "j2", "j3", "j4"],
                    "plan": {"looks": [2, 4, 8]},
                    "protocol_version": 1,
                    "judge_lock": jlock,
                    "origin": "measured",
                }),
            )
            .unwrap();
    }

    for bad_args in [
        vec!["--s-official", "NaN"],
        vec!["--s-official", "-1.0"],
        vec!["--s-local", "-0.5"],
        vec!["--bad-draw", "1.0"],
        vec!["--bad-draw", "NaN"],
        vec!["--exclusive-runs", "0"],
        vec!["--predicted-mean", "NaN"],
    ] {
        let mut full = vec![
            "--home",
            home_s,
            "--pack",
            &toy_s,
            "--repo",
            repo.to_str().unwrap(),
            "chance",
            &cand_art,
        ];
        full.extend(bad_args.iter().copied());
        let out = run_hx(&full);
        assert_eq!(
            out.status.code(),
            Some(2),
            "hx chance {:?} must exit 2",
            bad_args
        );
    }

    // Without `--predicted-mean`, `hx chance` computes `cal.official_mean (1500.5) + verdict.mean (3.0) = 1503.5`!
    let ch_auto = run_hx(&[
        "--home",
        home_s,
        "--pack",
        &toy_s,
        "--repo",
        repo.to_str().unwrap(),
        "--json",
        "chance",
        &cand_art,
        "--lineage",
        "main",
    ]);
    assert_eq!(ch_auto.status.code(), Some(0));
    let ch_json: Value = serde_json::from_slice(&ch_auto.stdout).unwrap();
    let m = ch_json["chance"]["m"].as_f64().unwrap();
    assert!(
        (m - 1503.5).abs() < 1e-6,
        "expected predicted mean from calibration + verdict (1503.5), got {m}"
    );

    // 7. `hx goal amend` supersedes ALL non-terminal judges (`proposed`, `building`, `tested`, `locked`)!
    {
        let mut ledger = Ledger::open(&home).unwrap();
        ledger
            .append(
                "judge.changed",
                "owner",
                json!({"id": "k_prop", "goal": "g_act", "version": 1, "kind": "blocks", "state": "proposed"}),
            )
            .unwrap();
        ledger
            .append(
                "judge.changed",
                "runner",
                json!({"id": "k_bld", "goal": "g_act", "version": 2, "kind": "blocks", "state": "building"}),
            )
            .unwrap();
        ledger
            .append(
                "judge.changed",
                "runner",
                json!({"id": "k_tst", "goal": "g_act", "version": 3, "kind": "blocks", "state": "building"}),
            )
            .unwrap();
        ledger
            .append(
                "judge.changed",
                "bench",
                json!({"id": "k_tst", "goal": "g_act", "version": 3, "kind": "blocks", "state": "tested"}),
            )
            .unwrap();
        ledger
            .append(
                "judge.changed",
                "runner",
                json!({"id": "k_lck", "goal": "g_act", "version": 4, "kind": "blocks", "state": "building"}),
            )
            .unwrap();
        ledger
            .append(
                "judge.changed",
                "bench",
                json!({"id": "k_lck", "goal": "g_act", "version": 4, "kind": "blocks", "state": "tested"}),
            )
            .unwrap();
        ledger
            .append(
                "judge.changed",
                "owner",
                json!({"id": "k_lck", "goal": "g_act", "version": 4, "kind": "blocks", "state": "locked", "lock_hash": "c".repeat(64)}),
            )
            .unwrap();
    }
    let amended_world = tmp.path().join("world_amended.toml");
    fs::write(
        &amended_world,
        WORLD_CHARTER.replace("Keep unsubscribes low.", "Keep unsubscribes strictly <= 2."),
    )
    .unwrap();
    let amend_out = run_hx(&[
        "--home",
        home_s,
        "--json",
        "goal",
        "amend",
        "g_act",
        amended_world.to_str().unwrap(),
        "--reason",
        "tighten limit",
    ]);
    assert_eq!(amend_out.status.code(), Some(0));
    let amend_json: Value = serde_json::from_slice(&amend_out.stdout).unwrap();
    let sup_list: Vec<&str> = amend_json["superseded_judges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for expected in ["k_prop", "k_bld", "k_tst", "k_lck"] {
        assert!(
            sup_list.contains(&expected),
            "expected {expected} to be superseded, got {sup_list:?}"
        );
    }

    // 8. `find_ledger_done_evidence` filters by goal_id, exact metric, and real rung (no cross-goal leak / LIKE / fabricated outcome).
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "goal",
            "new",
            world_charter_path.to_str().unwrap(),
            "--id",
            "g_done_a"
        ])
        .status
        .code(),
        Some(0)
    );
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "goal",
            "new",
            world_charter_path.to_str().unwrap(),
            "--id",
            "g_done_b"
        ])
        .status
        .code(),
        Some(0)
    );
    {
        let mut ledger = Ledger::open(&home).unwrap();
        let p_a = ledger
            .store_blob(custom_blocks_plan("g_done_a", "custom_views_24h").as_bytes())
            .unwrap();
        ledger
            .append(
                "plan.recorded",
                "runner",
                json!({"id": "m_da", "goal": "g_done_a", "kind": "blocks", "plan": p_a, "leg": "l1", "valid": true}),
            )
            .unwrap();
        let p_b = ledger
            .store_blob(custom_blocks_plan("g_done_b", "custom_views_24h").as_bytes())
            .unwrap();
        ledger
            .append(
                "plan.recorded",
                "runner",
                json!({"id": "m_db", "goal": "g_done_b", "kind": "blocks", "plan": p_b, "leg": "l2", "valid": true}),
            )
            .unwrap();
    }
    assert_eq!(
        run_hx(&["--home", home_s, "judge", "adopt", "m_da", "--judge", "k_da"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        run_hx(&["--home", home_s, "judge", "adopt", "m_db", "--judge", "k_db"])
            .status
            .code(),
        Some(0)
    );
    // Record observation for `g_done_b` ONLY + a loose statement claim mentioning `custom_views_24h` without goal/outcome rung!
    {
        let mut ledger = Ledger::open(&home).unwrap();
        let pay_b = sha256_hex(b"pay-for-g-done-b");
        stage_action(
            &mut ledger,
            "release",
            &StageActionRequest {
                id: "act_b".to_string(),
                goal: "g_done_b".to_string(),
                action_type: "post".to_string(),
                mode: Some(ActionMode::Manual),
                payload_hash: pay_b,
                job: None,
                slot: Some(1),
                block_hash: None,
                canary: false,
                canary_guard: None,
            },
        )
        .unwrap();
        ledger
            .append(
                "observation.recorded",
                "watcher",
                json!({
                    "id": "obs_for_b",
                    "metric": "custom_views_24h",
                    "value": 999.0,
                    "source": "import",
                    "action": "act_b",
                    "horizon_s": 86400,
                    "unexplained": false,
                }),
            )
            .unwrap();
        ledger
            .append(
                "claim.added",
                "watcher",
                json!({
                    "id": "c_loose",
                    "kind": "fact",
                    "statement": "Unrelated note mentioning custom_views_24h = 888",
                    "origin": "observed",
                    "value": 888.0,
                    "class": "private",
                }),
            )
            .unwrap();
    }
    // `g_done_a` MUST NOT close using `g_done_b`'s observation or `c_loose`!
    let close_a_fail = run_hx(&[
        "--home", home_s, "goal", "close", "g_done_a", "--state", "done",
    ]);
    assert_eq!(close_a_fail.status.code(), Some(1));
    // `g_done_b` DOES close using its own goal-scoped observation `obs_for_b`!
    let close_b_ok = run_hx(&[
        "--home", home_s, "goal", "close", "g_done_b", "--state", "done",
    ]);
    assert_eq!(
        close_b_ok.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&close_b_ok.stderr)
    );

    // 9. Item 14: `hx observe import` reads default `expected_horizons` from pack/plan when `--horizon` omitted!
    let off_horizon_file = tmp.path().join("off_horizon.json");
    fs::write(
        &off_horizon_file,
        serde_json::to_string_pretty(&json!({
            "readings": [{
                "metric": "follows_24h",
                "value": 42.0,
                "horizon_s": 3600,
                "at_source": "2027-01-10T00:00:00Z"
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    // Passing `--pack packs/toy-world` without `--horizon` MUST enforce `follows_24h=86400` and reject `horizon_s=3600`!
    let world_s = toy_world_pack_dir().to_string_lossy().into_owned();
    let off_out = run_hx(&[
        "--home",
        home_s,
        "--pack",
        &world_s,
        "observe",
        "import",
        off_horizon_file.to_str().unwrap(),
    ]);
    assert_eq!(
        off_out.status.code(),
        Some(1),
        "expected default pack horizon (86400s) to reject off-horizon 3600s reading"
    );
}
