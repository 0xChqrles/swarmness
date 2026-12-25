//! End-to-end M6 CLI acceptance tests covering:
//! - `hx feed [--goal ID] [--since TIME] [--follow]` (plain & `--json`, supervisor down, embargo withholding)
//! - `hx leg debrief <leg> [--prompt TEXT] [--stub] [--no-resume]` (`leg_running` refusal, resume + fallback, canary isolation)
//! - `hx talk [<goal>] [--message TEXT] [--stub]` (hard ledger header, response, staged proposals, disabled refusal)
//! - `hx proposal list|accept|reject`
//! - `hx strategist status|enable|disable|mode|reset`
//! - `hx doctor --item D-25`
//! - Full Spec 12 §10 worked rehearsal ("Reach 1M subscribers on a video platform")
//! - `hx test m6` verifying exit 0 and all 10 tests `M6-T01..M6-T10` pass!

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use chrono::{Duration, TimeZone, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;

use hx_adapters::clock::{Clock, TestClock};
use hx_bench::strategist_runner::{
    assign_unsteered_lane, StrategistRunner, StrategistRunnerConfig, StrategistSessionResponse,
    StrategistWakeupOutcome, StubStrategistRunner,
};
use hx_core::{
    compile_brief, compute_vendor_clearance, export_filtered_ledger_for_strategist, sha256_hex,
    validate_brief_citations, BriefRequest, CombineContext, CombinePieceSpec, Ledger,
    ProposalRequest, HARD_HEADER_BEGIN,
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

fn run_hx(args: &[&str]) -> Output {
    Command::new(hx_bin())
        .args(args)
        .output()
        .expect("spawn hx")
}

const VIDEO_CHARTER_TOML: &str = r#"
[goal]
statement = "Reach 1M subscribers on a video platform."
horizon = "2027-12-31T00:00:00Z"
class = "private"

[done]
text = "Reach 1,000,000 observed subscribers."

[budget]
quota_share = { claude = 0.5, codex = 0.5 }
grading_share = 0.0
strategist_share = 0.05
owner_minutes_per_week = 60
money = 0

[strategist]
enabled = false
mode = "propose"
provider = "claude"

[[action]]
type = "post"
mode = "manual"
max_per_day = 2
max_total = 100

[forbidden]
types = ["direct_message"]
extra = []

[[limit]]
text = "Never promise what the video does not deliver."
"#;

fn attest_provider_via_cli(home_s: &str, provider: &str, clearance: &str) {
    for (subj, val) in [
        ("overflow", "off"),
        ("training_switch", "off"),
        ("clearance", clearance),
    ] {
        let out = run_hx(&["--home", home_s, "attest", provider, subj, val]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "attest {provider} {subj}={val} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn hx_m6_cli_controls_exit_codes_and_guards() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();

    let charter_path = tmp.path().join("charter.toml");
    fs::write(&charter_path, VIDEO_CHARTER_TOML).unwrap();

    // Record charter `g3` via CLI.
    let new_goal = run_hx(&[
        "--home",
        home_s,
        "--json",
        "goal",
        "new",
        charter_path.to_str().unwrap(),
        "--id",
        "g3",
    ]);
    assert_eq!(new_goal.status.code(), Some(0));

    // Attest claude=private, agy=open.
    attest_provider_via_cli(home_s, "claude", "private");
    attest_provider_via_cli(home_s, "agy", "open");

    // 1. Default off: `hx strategist status g3 --json` shows enabled=false, mode=propose.
    let st_off = run_hx(&["--home", home_s, "--json", "strategist", "status", "g3"]);
    assert_eq!(st_off.status.code(), Some(0));
    let st_json: Value = serde_json::from_slice(&st_off.stdout).unwrap();
    assert_eq!(st_json["enabled"], false);
    assert_eq!(st_json["mode"], "propose");

    // 2. `hx talk g3 --stub` refuses while strategist is disabled (exit 1).
    let talk_disabled = run_hx(&[
        "--home",
        home_s,
        "talk",
        "g3",
        "--message",
        "status?",
        "--stub",
    ]);
    assert_eq!(talk_disabled.status.code(), Some(1));

    // 3. Invalid CLI arguments exit 2!
    let bad_mode = run_hx(&["--home", home_s, "strategist", "mode", "g3", "autopilot"]);
    assert_eq!(bad_mode.status.code(), Some(2));
    let bad_since = run_hx(&["--home", home_s, "feed", "--since", "not-a-timestamp"]);
    assert_eq!(bad_since.status.code(), Some(2));

    // 4. Enable strategist, switch mode to `file` and back to `propose`, reset session.
    assert_eq!(
        run_hx(&["--home", home_s, "strategist", "enable", "g3"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        run_hx(&["--home", home_s, "strategist", "mode", "g3", "file"])
            .status
            .code(),
        Some(0)
    );
    let st_file: Value = serde_json::from_slice(
        &run_hx(&["--home", home_s, "--json", "strategist", "status", "g3"]).stdout,
    )
    .unwrap();
    assert_eq!(st_file["enabled"], true);
    assert_eq!(st_file["mode"], "file");

    assert_eq!(
        run_hx(&["--home", home_s, "strategist", "mode", "g3", "propose"])
            .status
            .code(),
        Some(0)
    );

    // 5. Open-only Google (`agy`) refused on private `hx talk` (exit 1, reason `class`).
    let agy_talk = run_hx(&[
        "--home",
        home_s,
        "talk",
        "g3",
        "--provider",
        "agy",
        "--message",
        "hi",
        "--stub",
    ]);
    assert_eq!(agy_talk.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&agy_talk.stderr).contains("class"),
        "expected class refusal for agy, got stderr={}",
        String::from_utf8_lossy(&agy_talk.stderr)
    );

    // 6. `hx strategist reset g3 --json` compacts & restarts cleanly.
    let reset_out = run_hx(&["--home", home_s, "--json", "strategist", "reset", "g3"]);
    assert_eq!(
        reset_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&reset_out.stderr)
    );
    let reset_json: Value = serde_json::from_slice(&reset_out.stdout).unwrap();
    assert_eq!(reset_json["compacted"], true);
    assert!(reset_json["notebook_hash"]
        .as_str()
        .is_some_and(|s| s.len() == 64));

    // 7. Disable strategist again -> `hx strategist status` reflects enabled=false.
    assert_eq!(
        run_hx(&["--home", home_s, "strategist", "disable", "g3"])
            .status
            .code(),
        Some(0)
    );
    let st_after: Value = serde_json::from_slice(
        &run_hx(&["--home", home_s, "--json", "strategist", "status", "g3"]).stdout,
    )
    .unwrap();
    assert_eq!(st_after["enabled"], false);

    // 8. `hx doctor --item D-25` exits 0 and records cleanly with zero model calls.
    let doc_out = run_hx(&[
        "--home",
        home_s,
        "--json",
        "doctor",
        "--item",
        "D-25",
        "--no-path-search",
    ]);
    assert_eq!(doc_out.status.code(), Some(0));
    let doc_json: Value = serde_json::from_slice(&doc_out.stdout).unwrap();
    assert_eq!(doc_json["model_calls_made"], 0);
    assert_eq!(doc_json["records"].as_array().unwrap().len(), 3);
}

#[test]
fn spec_12_section_10_full_worked_rehearsal_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let home_s = home.to_str().unwrap();

    // --- Step 1: Charter `g3`, attest cleared providers, lock judge `k1`, enable strategist ---
    let charter_path = tmp.path().join("g3.toml");
    fs::write(&charter_path, VIDEO_CHARTER_TOML).unwrap();
    assert_eq!(
        run_hx(&[
            "--home",
            home_s,
            "goal",
            "new",
            charter_path.to_str().unwrap(),
            "--id",
            "g3",
        ])
        .status
        .code(),
        Some(0)
    );
    attest_provider_via_cli(home_s, "claude", "private");
    attest_provider_via_cli(home_s, "codex", "private");
    assert_eq!(
        run_hx(&["--home", home_s, "strategist", "enable", "g3"])
            .status
            .code(),
        Some(0)
    );

    // Seed base, judge `k1`, unproven relation (4 points), 3 account legs (`c12`), an embargoed leg,
    // a running leg (for `leg_running` test), and unsteered lane `l9` exploring documentary pacing.
    let clock = Arc::new(TestClock::new(
        Utc.with_ymd_and_hms(2027, 2, 1, 8, 0, 0).unwrap(),
    ));
    {
        let mut ledger = Ledger::open(&home).unwrap();
        ledger
            .append(
                "control.changed",
                "owner",
                json!({
                    "control": "lease",
                    "active": true,
                    "until": (clock.now() + Duration::hours(24)).to_rfc3339(),
                }),
            )
            .unwrap();
        ledger
            .append(
                "artifact.built",
                "bench",
                json!({"hash": "art_b1", "commit": "c_b1", "use": "base", "toolchain": "t", "flags": ""}),
            )
            .unwrap();
        ledger
            .append(
                "base.changed",
                "bench",
                json!({
                    "id": "b1",
                    "commit": "c_b1",
                    "artifact": "art_b1",
                    "origin": "ours",
                    "lineage": "main",
                    "class": "private",
                    "owner_confirmed": true,
                }),
            )
            .unwrap();
        ledger
            .append(
                "judge.changed",
                "owner",
                json!({
                    "id": "k1",
                    "goal": "g3",
                    "version": 1,
                    "kind": "blocks",
                    "state": "locked",
                    "lock_hash": sha256_hex(b"k1-lock"),
                    "audit_uses_max": 20,
                }),
            )
            .unwrap();
        ledger
            .append(
                "calibration.recorded",
                "bench",
                json!({
                    "id": "x1",
                    "kind": "relation",
                    "lineage": "main",
                    "evaluator_id": "eval-1",
                    "local_mean": 40.0,
                    "official_mean": 42.0,
                    "offset": 2.0,
                    "error": 5.0,
                    "from_metric": "predicted_follows",
                    "to_metric": "follows_24h",
                    "points": 4,
                    "state": "unproven",
                }),
            )
            .unwrap();

        // Observation/claim `c12`: 68% of viewers drop before second 3 (`observed`).
        ledger
            .append(
                "claim.added",
                "watcher",
                json!({
                    "id": "c12",
                    "kind": "fact",
                    "statement": "68% of viewers drop before second 3 on imported past videos",
                    "origin": "observed",
                    "value": 68.0,
                    "class": "private",
                }),
            )
            .unwrap();

        let brief_blob = ledger
            .store_blob(b"# Account Brief\nAnalyze past videos.\n")
            .unwrap();
        for idx in 1..=3 {
            let qid = format!("q_acc_{idx}");
            let lid = format!("l_acc_{idx}");
            let rblob = ledger
                .store_blob(
                    serde_json::to_vec(&json!({
                        "answer": "yes",
                        "summary": format!("Account pass {idx}: 68% drop before second 3."),
                        "evidence": ["c12"],
                        "cards": [],
                        "surprises": [],
                        "unfinished": "",
                    }))
                    .unwrap()
                    .as_slice(),
                )
                .unwrap();
            ledger
                .append(
                    "question.created",
                    "owner",
                    json!({
                        "id": qid,
                        "kind": "account",
                        "statement": format!("Audit past videos batch {idx}"),
                        "class": "private",
                        "origin": "owner",
                        "card_allowance": 2,
                        "goal": "g3",
                        "base": "b1",
                    }),
                )
                .unwrap();
            ledger
                .append(
                    "leg.started",
                    "runner",
                    json!({
                        "id": lid,
                        "question": qid,
                        "family": "claude",
                        "provider": "claude",
                        "model": "stub",
                        "tool_version": "1.0",
                        "base": "b1",
                        "base_commit": "c_b1",
                        "brief": brief_blob,
                    }),
                )
                .unwrap();
            ledger
                .append(
                    "leg.ended",
                    "runner",
                    json!({"id": lid, "state": "closed", "end_class": "OK", "commit": "c_b1", "result": rblob}),
                )
                .unwrap();
            ledger
                .append(
                    "question.changed",
                    "supervisor",
                    json!({"id": qid, "state": "closed", "answer": "yes"}),
                )
                .unwrap();
        }

        // Embargoed leg to confirm `hx feed` hides it.
        let emb_blob = ledger
            .store_blob(b"{\"answer\":\"yes\",\"summary\":\"EMBARGO_REHEARSAL_HIDDEN\",\"evidence\":[],\"cards\":[],\"surprises\":[],\"unfinished\":\"\"}")
            .unwrap();
        ledger
            .append(
                "question.created",
                "owner",
                json!({
                    "id": "q_emb",
                    "kind": "build",
                    "statement": "In-flight blind test",
                    "class": "private",
                    "origin": "owner",
                    "card_allowance": 2,
                    "goal": "g3",
                    "base": "b1",
                }),
            )
            .unwrap();
        ledger
            .append(
                "leg.started",
                "runner",
                json!({
                    "id": "l_emb",
                    "question": "q_emb",
                    "family": "codex",
                    "provider": "codex",
                    "model": "stub",
                    "tool_version": "1.0",
                    "base": "b1",
                    "base_commit": "c_b1",
                    "brief": brief_blob,
                }),
            )
            .unwrap();
        ledger
            .append(
                "claim.added",
                "runner",
                json!({
                    "id": "c_emb_card",
                    "kind": "card",
                    "statement": "EMBARGO_REHEARSAL_HIDDEN",
                    "origin": "derived",
                    "leg": "l_emb",
                    "embargo": "q_emb",
                    "class": "private",
                }),
            )
            .unwrap();
        ledger
            .append(
                "leg.ended",
                "runner",
                json!({"id": "l_emb", "state": "closed", "end_class": "OK", "commit": "c_b1", "result": emb_blob}),
            )
            .unwrap();

        // Unsteered lane (`l9`) exploring documentary pacing (initially running!).
        ledger
            .append(
                "question.created",
                "supervisor",
                json!({
                    "id": "q_doc_pacing",
                    "kind": "build",
                    "statement": "Explore quiet documentary pacing",
                    "pool": "documentary_pacing",
                    "class": "private",
                    "origin": "owner",
                    "unsteered": true,
                    "card_allowance": 3,
                    "goal": "g3",
                    "base": "b1",
                }),
            )
            .unwrap();
        assign_unsteered_lane(&mut ledger, "g3", 3, "blocks").unwrap();
        ledger
            .append(
                "leg.started",
                "runner",
                json!({
                    "id": "l9",
                    "question": "q_doc_pacing",
                    "family": "claude",
                    "provider": "claude",
                    "model": "stub",
                    "tool_version": "1.0",
                    "base": "b1",
                    "base_commit": "c_b1",
                    "brief": brief_blob,
                    "session": "sess-l9-doc",
                }),
            )
            .unwrap();
        ledger
            .append(
                "leg.changed",
                "runner",
                json!({"id": "l9", "state": "running"}),
            )
            .unwrap();
    }

    // --- Step 2: `hx feed` (plain, `--json`, and `--follow --max-polls 1`) with supervisor down ---
    let feed_plain = run_hx(&["--home", home_s, "feed", "--goal", "g3"]);
    assert_eq!(feed_plain.status.code(), Some(0));
    let feed_txt = String::from_utf8_lossy(&feed_plain.stdout);
    assert!(feed_txt.contains("68% drop before second 3"));
    assert!(!feed_txt.contains("EMBARGO_REHEARSAL_HIDDEN"));

    let feed_json_out = run_hx(&["--home", home_s, "--json", "feed", "--goal", "g3"]);
    assert_eq!(feed_json_out.status.code(), Some(0));
    let feed_json: Value = serde_json::from_slice(&feed_json_out.stdout).unwrap();
    assert!(feed_json["withheld_embargoed"].as_u64().unwrap() >= 2);
    assert!(!String::from_utf8_lossy(&feed_json_out.stdout).contains("EMBARGO_REHEARSAL_HIDDEN"));

    let feed_follow = run_hx(&[
        "--home",
        home_s,
        "feed",
        "--goal",
        "g3",
        "--follow",
        "--max-polls",
        "1",
    ]);
    assert_eq!(feed_follow.status.code(), Some(0));

    // Confirm debriefing `l9` while `running` is refused with `leg_running` (exit 1)!
    let running_deb = run_hx(&[
        "--home",
        home_s,
        "leg",
        "debrief",
        "l9",
        "--prompt",
        "early check",
        "--stub",
    ]);
    assert_eq!(running_deb.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&running_deb.stderr).contains("leg_running"));

    // --- Step 3: Morning strategist digest stages `pr1`, `pr2`, `pr3` with `relation: unproven` ---
    let (pr1_id, pr3_id) = {
        let mut ledger = Ledger::open(&home).unwrap();
        let mut runner = StrategistRunner::new(StrategistRunnerConfig::default(), clock.clone());
        let mut p1 = ProposalRequest::ask(
            "g3",
            "build",
            "Test 3 visual-hook structures targeting 3-second retention",
        );
        p1.sources = vec!["c12".to_string()];
        let p2 = ProposalRequest::ask(
            "g3",
            "account",
            "Compare watch time by video length across stored observations",
        );
        let p3 = ProposalRequest::ask(
            "g3",
            "build",
            "Overly flashy clickbait thumbnail experiment",
        );
        let stub = StubStrategistRunner::with_single(StrategistSessionResponse {
            notebook: Some(
                "# Opening Week Notebook\n- Early viewer drop is 68 percent [c12, observed].\n- Relation has 4 points [x1].\n"
                    .to_string(),
            ),
            digest_body: Some(
                "Morning digest: early drop 68% [c12, observed]. Proposing follow-ups.".to_string(),
            ),
            proposals: vec![p1, p2, p3],
            quota_used_delta: 0.005,
            ..Default::default()
        });
        let StrategistWakeupOutcome::Woke(rep) = runner
            .run_scheduled_digest(
                &home,
                &mut ledger,
                "g3",
                "claude",
                "stub",
                "1.0",
                &stub,
                None,
            )
            .unwrap()
        else {
            panic!("expected morning digest wake-up");
        };
        let dig = rep.digest_text.as_deref().unwrap();
        assert!(dig.starts_with(HARD_HEADER_BEGIN));
        assert!(dig.contains("relation: unproven (4 points)"));
        assert_eq!(rep.proposal_outcomes.len(), 3);
        let ids: Vec<String> = rep
            .proposal_outcomes
            .iter()
            .map(|o| match o {
                hx_core::ProposalOutcome::Staged { proposal_id, .. } => proposal_id.clone(),
                _ => panic!("expected staged proposal"),
            })
            .collect();
        (ids[0].clone(), ids[2].clone())
    };

    // --- Step 4: `hx talk g3 --stub`, `hx proposal list`, `accept pr1`, `reject pr3` ---
    let talk_out = run_hx(&[
        "--home",
        home_s,
        "talk",
        "g3",
        "--message",
        "Let's discuss editorial angle on the 3-second drop",
        "--stub",
    ]);
    assert_eq!(
        talk_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&talk_out.stderr)
    );
    let talk_txt = String::from_utf8_lossy(&talk_out.stdout);
    assert!(talk_txt.contains(HARD_HEADER_BEGIN));
    assert!(talk_txt.contains("relation: unproven (4 points)"));
    assert!(talk_txt.contains(&pr1_id));

    let list_out = run_hx(&[
        "--home", home_s, "--json", "proposal", "list", "--goal", "g3",
    ]);
    assert_eq!(list_out.status.code(), Some(0));
    let listed: Vec<Value> = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(listed.len(), 3);

    let accept_out = run_hx(&["--home", home_s, "--json", "proposal", "accept", &pr1_id]);
    assert_eq!(accept_out.status.code(), Some(0));
    let accepted_json: Value = serde_json::from_slice(&accept_out.stdout).unwrap();
    let accepted_qid = accepted_json["question_id"].as_str().unwrap().to_string();

    let reject_out = run_hx(&[
        "--home",
        home_s,
        "--json",
        "proposal",
        "reject",
        &pr3_id,
        "--reason",
        "avoid clickbait",
    ]);
    assert_eq!(reject_out.status.code(), Some(0));

    // --- Step 5: Blind fresh workers (`Claude` & `GPT`) compile method-free briefs for accepted_qid ---
    {
        let mut ledger = Ledger::open(&home).unwrap();
        for (prov, leg_id) in [("claude", "l101"), ("codex", "l102")] {
            let vc = compute_vendor_clearance(&ledger, prov).unwrap();
            let brief = compile_brief(
                &ledger,
                &BriefRequest::new(leg_id, &accepted_qid, &vc.family, vc.clearance),
            )
            .unwrap();
            ledger
                .append(
                    "leg.started",
                    "runner",
                    json!({
                        "id": leg_id,
                        "question": accepted_qid,
                        "family": vc.family,
                        "provider": prov,
                        "model": "stub",
                        "tool_version": "1.0",
                        "base": "b1",
                        "base_commit": "c_b1",
                        "brief": brief.sha256,
                    }),
                )
                .unwrap();
            validate_brief_citations(&ledger, &brief.text).unwrap();
            let low = brief.text.to_ascii_lowercase();
            assert!(!low.contains("strategist"));
            assert!(!low.contains("hx talk"));
        }
    }

    // --- Step 6: Unsteered lane `l9` finishes with quiet-opening surprise (`v44`, `observed`, `leading`) ---
    let surprise_text = "quiet openings outperformed loud hooks on 7-day net subscribers";
    {
        let mut ledger = Ledger::open(&home).unwrap();
        let l9_res = ledger
            .store_blob(
                serde_json::to_vec(&json!({
                    "answer": "yes",
                    "summary": "Documentary quiet opening delivered surprise 7d gain.",
                    "evidence": ["v44"],
                    "cards": [{"name": "quiet-opening-card"}],
                    "surprises": [surprise_text],
                    "unfinished": "",
                }))
                .unwrap()
                .as_slice(),
            )
            .unwrap();
        ledger
            .append(
                "artifact.built",
                "bench",
                json!({"hash": "art_l9", "commit": "c_l9", "use": "candidate", "toolchain": "t", "flags": ""}),
            )
            .unwrap();
        ledger
            .append(
                "series.opened",
                "bench",
                json!({
                    "id": "s_l9",
                    "use": "candidate",
                    "question": "q_doc_pacing",
                    "leg": "l9",
                    "base": "b1",
                    "base_artifact": "art_b1",
                    "artifact": "art_l9",
                    "evaluator_id": "eval-1",
                    "protocol_version": 1,
                    "judge_lock": sha256_hex(b"k1-lock"),
                }),
            )
            .unwrap();
        ledger
            .append(
                "verdict.recorded",
                "bench",
                json!({
                    "id": "v44",
                    "series": "s_l9",
                    "outcome": "accepted",
                    "mean": 18.2,
                    "se": 2.4,
                    "jobs_used": 4,
                    "jobs": ["j1", "j2", "j3", "j4"],
                    "plan": {},
                    "protocol_version": 1,
                    "judge_lock": sha256_hex(b"k1-lock"),
                    "origin": "observed",
                    "rung": "leading",
                    "unsteered": true,
                }),
            )
            .unwrap();
        ledger
            .append(
                "leg.ended",
                "runner",
                json!({"id": "l9", "state": "closed", "end_class": "OK", "commit": "c_l9", "result": l9_res}),
            )
            .unwrap();
        ledger
            .append(
                "question.changed",
                "supervisor",
                json!({"id": "q_doc_pacing", "state": "closed", "answer": "yes"}),
            )
            .unwrap();
        // Explicitly record D-25 = "yes" for claude so interactive debrief resume is permitted
        // (debrief fails closed to Fallback when D-25 is missing, "unknown", or "no").
        ledger
            .append(
                "doctor.recorded",
                "runner",
                json!({
                    "item": "D-25",
                    "tool": "claude",
                    "answer": "yes",
                    "value": "interactive resume supported",
                    "checked_by": "owner",
                }),
            )
            .unwrap();
    }

    // --- Step 7: Strategist sees `v44` surprise in `hx talk`; owner debriefs `l9` & files fresh `hx ask` ---
    let talk_after_surprise = run_hx(&[
        "--home",
        home_s,
        "talk",
        "g3",
        "--message",
        "What surprised us on the unsteered lane?",
        "--stub",
    ]);
    assert_eq!(talk_after_surprise.status.code(), Some(0));
    let talk2_txt = String::from_utf8_lossy(&talk_after_surprise.stdout);
    assert!(
        talk2_txt.contains(surprise_text),
        "strategist talk did not surface unsteered surprise:\n{talk2_txt}"
    );

    let canary = "CANARY_SEC10_DEBRIEF_L9_PRIVATE";
    let deb_out = run_hx(&[
        "--home",
        home_s,
        "--json",
        "leg",
        "debrief",
        "l9",
        "--prompt",
        &format!("What did you notice about quiet openings? ({canary})"),
        "--stub",
    ]);
    assert_eq!(
        deb_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&deb_out.stderr)
    );
    let deb_json: Value = serde_json::from_slice(&deb_out.stdout).unwrap();
    assert_eq!(deb_json["mode"], "resume");
    assert_eq!(
        deb_json["launch_context"]["disabled_ask_verbs"],
        json!(["measure", "done"])
    );

    // Also exercise fallback mode via `--no-resume`!
    let deb_fb = run_hx(&[
        "--home",
        home_s,
        "--json",
        "leg",
        "debrief",
        "l9",
        "--prompt",
        "Follow-up in fallback mode",
        "--stub",
        "--no-resume",
    ]);
    assert_eq!(deb_fb.status.code(), Some(0));
    let deb_fb_json: Value = serde_json::from_slice(&deb_fb.stdout).unwrap();
    assert_eq!(deb_fb_json["mode"], "fallback");
    assert!(deb_fb_json["launch_context"]["fallback_seed"].is_object());

    // Owner files a fresh `combine` question via `hx ask` pairing quiet opening with visual pacing.
    let ask_out = run_hx(&[
        "--home",
        home_s,
        "ask",
        "--kind",
        "combine",
        "--pool",
        "opening_pacing",
        "Combine quiet opening from documentary pacing with new visual hook structure",
    ]);
    assert_eq!(
        ask_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&ask_out.stderr)
    );

    // Confirm debrief canary NEVER leaked into feed, strategist snapshot, or fresh combine brief!
    let feed_final = run_hx(&["--home", home_s, "--json", "feed", "--goal", "g3"]);
    assert!(!String::from_utf8_lossy(&feed_final.stdout).contains(canary));

    let mut ledger = Ledger::open(&home).unwrap();
    let vc = compute_vendor_clearance(&ledger, "claude").unwrap();
    let snap = export_filtered_ledger_for_strategist(&ledger, "g3", &vc).unwrap();
    assert!(!snap.to_canonical_json().unwrap().contains(canary));

    // Register two pieces for the combine brief (quiet opening + visual hook) and verify canary isolation.
    let p1_blob = ledger.store_blob(b"diff quiet opening").unwrap();
    let p2_blob = ledger.store_blob(b"diff visual hook").unwrap();
    ledger
        .append(
            "piece.changed",
            "bench",
            json!({
                "id": "p1",
                "state": "confirmed",
                "patch": p1_blob,
                "switch": "quiet_opening",
                "base": "b1",
                "class": "private",
            }),
        )
        .unwrap();
    ledger
        .append(
            "piece.changed",
            "bench",
            json!({
                "id": "p2",
                "state": "confirmed",
                "patch": p2_blob,
                "switch": "visual_hook",
                "base": "b1",
                "class": "private",
            }),
        )
        .unwrap();

    let combine_qid: String = ledger
        .connection()
        .query_row(
            "SELECT id FROM question WHERE kind = 'combine' ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let mut combine_req = BriefRequest::new("l103", &combine_qid, &vc.family, vc.clearance);
    combine_req.combine = Some(CombineContext {
        pieces: vec![
            CombinePieceSpec {
                piece_id: "p1".to_string(),
                patch_file: "inbox/p1.patch".to_string(),
            },
            CombinePieceSpec {
                piece_id: "p2".to_string(),
                patch_file: "inbox/p2.patch".to_string(),
            },
        ],
    });
    let combine_brief = compile_brief(&ledger, &combine_req).unwrap();
    assert!(!combine_brief.text.contains(canary));
}

#[test]
fn hx_test_m6_cli_passes_all_ten_acceptance_tests() {
    let root = repo_root();
    let toy = root.join("packs/toy");
    let taste = root.join("packs/toy-taste");
    let world = root.join("packs/toy-world");

    let out = run_hx(&[
        "--json",
        "test",
        "m6",
        "--toy-pack",
        toy.to_str().unwrap(),
        "--toy-taste-pack",
        taste.to_str().unwrap(),
        "--toy-world-pack",
        world.to_str().unwrap(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "hx test m6 failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let results: Vec<Value> = serde_json::from_slice(&out.stdout).expect("parse hx test m6 JSON");
    assert_eq!(results.len(), 10, "expected 10 M6 acceptance tests");
    for (idx, r) in results.iter().enumerate() {
        let expected_id = format!("M6-T{:02}", idx + 1);
        assert_eq!(r["id"], expected_id);
        assert_eq!(
            r["status"], "pass",
            "expected {expected_id} to pass, got {r}"
        );
    }

    // Verify unknown test id returns exit 1 (Spec 09 §2: hx test uses only 0 and 1).
    let bad = run_hx(&["test", "m6", "M6-T99"]);
    assert_eq!(bad.status.code(), Some(1));
}
