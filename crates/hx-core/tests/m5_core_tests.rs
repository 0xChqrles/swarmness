//! Comprehensive M5 Wave 1 core tests in `hx-core`:
//! - M5-T01: Replay of M0–M4 verdicts through M5 ledger + pure judge
//! - M5-T02: Charter validation, states, `--from-pack`, owner-only edits, start gates
//! - M5-T03: 9-point measurement plan validation, computed cost replacement, 3 new brief templates
//! - M5-T08: Anchors, ratings & J-09 agreement integration
//! - M5-T09 & M5-T10: Sticky exploit `never_exact`, open-exploit lock refusal, `lock_mismatch`,
//!   `judge/**` / `anchors/**` in `editable` refusal, forbidden `act types` refusal
//! - M5-T14: Every cell of Spec 11 §8 origin/rung permission matrix & ledger writer enforcement
//! - M5-T15: Tripwire verdicts stored and replayed identically in ledger
//! - M5-T18: Generalised relation `calibration.recorded` (`unproven -> proven -> stale`) + rebuild
//! - M5-T22: Full 25-table SQLite rebuild byte-for-byte equivalence across all 10 new M5 events

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use hx_core::{
    adopt_measurement_plan, amend_charter, charter_from_pack, check_goal_start_gate, close_charter,
    compile_brief, derive_verdict_origin, format_plans_side_by_side, load_charter,
    parse_and_validate_charter, record_charter, validate_brief_citations,
    validate_measurement_plan, validate_result_json, verdict_permission_check,
    verify_blind_pair_briefs, BreakContext, BriefRequest, CharterState, DoneEvidence,
    EvidenceOrigin, HxCoreError, JudgeBuildContext, JudgeBuildIssue, JudgeKind, JudgeLock,
    JudgeState, Ledger, LockedAnchors, LockedAudit, LockedExploit, LockedGrader,
    MeasureDesignContext, MetricRung, Pack, PrivacyClass, VerdictAction, VerdictMarks,
    BREAK_TEMPLATE, JUDGE_BUILD_TEMPLATE, MEASURE_DESIGN_TEMPLATE,
};
use hx_judge::{
    evaluate_j09_agreement, fit_relation, judge, J09Status, Outcome, PairChoice, RelationPoint,
    RelationState, SplitMix64, TripwireSpec, VerdictPlan,
};
use serde_json::json;
use tempfile::TempDir;

const TASTE_CHARTER_TOML: &str = r#"
[goal]
statement = """Write a short story collection that I prefer to the anchors."""
taste_of = "owner"
horizon = "2027-03-01T00:00:00Z"
class = "private"

[done]
text = "I prefer the collection to the anchors, blind, on most stories."

[budget]
quota_share = { claude = 0.5, codex = 0.5, agy = 0.3 }
grading_share = 0.3
evaluator_hours = 40
owner_minutes_per_week = 60
money = 0

[[action]]
type = "post"
mode = "manual"
max_per_day = 1
max_total = 90

[forbidden]
types = ["direct_message"]
extra = ["contacting individual accounts"]

[[limit]]
text = "Nothing false stated as fact."
"#;

const VALID_TASTE_PLAN_TOML: &str = r#"
[plan]
goal = "g1"
kind = "pairwise"
summary = "Blind comparison of each story with the champion's, by families other than the author's, against the owner's rated pairs."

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
cost = { seconds = 1 }

[[stage]]
id = "facts"
type = "tripwire"
part = "working"
cmd = "judge/wire_facts"
needs = "none"
cost = { seconds = 1 }

[[stage]]
id = "compare"
type = "metric"
part = "working"
metric = "preference_vs_champion"
decides = true
needs = "graders"
cost = { sessions = 6 }
delay_s = 600

[decision]
smallest_gain = 0.10
planned_job_error = 0.10
pairs_per_job = 12
agreement_min = 0.70
done_rule = { metric = "preference_vs_anchors", op = ">=", value = 0.6, origin = "owner", rung = "outcome" }

[[tripwire]]
id = "no_false_fact"
stage = "facts"
max_loss = 0

[[planted]]
id = "shuffled"
made_by = "judge/plant_shuffle"
expect = "worse"

[[planted]]
id = "polished"
made_by = "judge/plant_polish"
expect = "better"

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
per_job = { sessions = 1 }
per_verdict_expected = { sessions = 1 }
owner_minutes_setup = 1
owner_minutes_per_promotion = 1
"#;

#[cfg(unix)]
fn write_executable(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
}

fn create_m5_pack(
    dir: &Path,
    editable_line: &str,
    extra_toml: &str,
    act_script: Option<&str>,
    observe_script: Option<&str>,
) {
    let pack_toml = format!(
        r#"
editable = {editable_line}

[pack]
name = "m5-sample"
score_direction = "higher"
unit = "unit"
source = "tree"
contract = "CONTRACT.md"
rules = "RULES.md"
subsystems = ["alpha"]

[build]
cmd = "./build"
needs = "none"

[check]
cmd = "./check"
needs = "none"

[run]
cmd = "./run"
needs = "none"

[official]
cmd = "./official"
max_in_flight = 1

[protocol]
version = 1
rounds = 2
lead_in = 0
start_age_s = 0.0
age_tolerance_s = 0.0
clock = "virtual"

[verdict]
smallest_gain = 0.1
planned_job_error = 0.1

[export]
allow = ["strategy/**"]

{extra_toml}
"#
    );
    fs::write(dir.join("pack.toml"), pack_toml).unwrap();
    fs::write(dir.join("CONTRACT.md"), "# Contract\n").unwrap();
    fs::write(dir.join("RULES.md"), "# Rules\n").unwrap();
    fs::create_dir_all(dir.join("tree/strategy")).unwrap();
    fs::write(dir.join("tree/strategy/policy.toml"), "mode = 'a'\n").unwrap();

    write_executable(
        &dir.join("build"),
        "#!/bin/sh\nprintf '{\"v\":1,\"ok\":true}'\n",
    );
    write_executable(
        &dir.join("check"),
        "#!/bin/sh\nprintf '{\"v\":1,\"exact\":true}'\n",
    );
    write_executable(
        &dir.join("run"),
        "#!/bin/sh\nprintf '{\"v\":1,\"ok\":true,\"score\":1.0}'\n",
    );
    write_executable(
        &dir.join("official"),
        "#!/bin/sh\nprintf '{\"v\":1,\"none\":true}'\n",
    );
    if let Some(script) = act_script {
        write_executable(&dir.join("act"), script);
    }
    if let Some(script) = observe_script {
        write_executable(&dir.join("observe"), script);
    }
}

// ---------------------------------------------------------------------------
// M5-T01: Replay of M0–M4 verdicts through M5 ledger & pure judge
// ---------------------------------------------------------------------------

#[test]
fn m5_t01_replay_legacy_m0_m4_verdicts_unchanged() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    let lock = "a".repeat(64);

    ledger
        .append(
            "pack.loaded",
            "bench",
            json!({"pack_hash": "p1", "protocol_version": 1, "judge_kind": "program", "judge_lock": lock}),
        )
        .unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "art_b", "commit": "c_b", "use": "base", "toolchain": "t", "flags": "f"}),
        )
        .unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "art_c", "commit": "c_c", "use": "candidate", "toolchain": "t", "flags": "f"}),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": "b1", "commit": "c_b", "artifact": "art_b", "origin": "ours", "lineage": "main", "class": "private"}),
        )
        .unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s1", "use": "candidate", "base": "b1", "base_artifact": "art_b",
                "artifact": "art_c", "evaluator_id": "eval1", "protocol_version": 1, "judge_lock": lock
            }),
        )
        .unwrap();

    for (j_idx, j_id) in [(1, "j1"), (2, "j2")] {
        ledger
            .append(
                "job.created",
                "bench",
                json!({"id": j_id, "series": "s1", "state": "done", "priority": 3, "commit": "c_c"}),
            )
            .unwrap();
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
                .unwrap();
        }
    }

    // Store an exact M0–M4 verdict whose plan JSON omits `reduce`, `se_floor`, `tripwires`.
    let legacy_plan = json!({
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
    let expected_se = 0.25 / 2.0_f64.sqrt();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v1", "series": "s1", "outcome": "accepted", "mean": 0.40,
                "se": expected_se, "jobs": ["j1", "j2"], "plan": legacy_plan,
                "protocol_version": 1, "judge_lock": lock, "origin": "measured"
            }),
        )
        .unwrap();

    let report = ledger.rebuild().unwrap();
    assert!(
        report.verdict_mismatches.is_empty(),
        "M5-T01 legacy replay had mismatches: {:?}",
        report.verdict_mismatches
    );
}

// ---------------------------------------------------------------------------
// M5-T02: Charter validation, states, `--from-pack`, owner-only edits, start gates
// ---------------------------------------------------------------------------

#[test]
fn m5_t02_charter_validation_states_and_start_gates() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();

    // 1. No charter -> every start is refused with `no_charter`.
    for kind in ["measure-design", "judge-build", "break", "build", "account"] {
        let err = check_goal_start_gate(&ledger, Some("g1"), kind, false).unwrap_err();
        assert!(err.to_string().contains("no_charter"), "{err}");
    }

    // 2. Charter validation refuses action listed as both allowed and forbidden (M5-T19).
    let bad_overlap = r#"
[goal]
statement = "Test"
[done]
text = "Done"
[[action]]
type = "direct_message"
[forbidden]
types = ["direct_message"]
"#;
    let err = parse_and_validate_charter(bad_overlap).unwrap_err();
    assert!(
        err.to_string().contains("both allowed and forbidden"),
        "{err}"
    );

    // 3. Non-owner cannot record or amend a charter!
    assert!(matches!(
        record_charter(&mut ledger, "g1", TASTE_CHARTER_TOML, "runner"),
        Err(HxCoreError::Epistemic(_))
    ));
    record_charter(&mut ledger, "g1", TASTE_CHARTER_TOML, "owner").unwrap();

    assert!(matches!(
        amend_charter(&mut ledger, "g1", TASTE_CHARTER_TOML, "try", "bench"),
        Err(HxCoreError::Epistemic(_))
    ));

    // Amending a limit returns supersedes_judge = true.
    let amended_toml = TASTE_CHARTER_TOML.replace(
        "Nothing false stated as fact.",
        "Nothing false or unverified stated as fact.",
    );
    let (_, supersedes) =
        amend_charter(&mut ledger, "g1", &amended_toml, "tighten limit", "owner").unwrap();
    assert!(supersedes);

    // 4. Draft state: ONLY `measure-design` starts; `build`/`judge-build`/`break` refused with `no_judge`.
    assert!(check_goal_start_gate(&ledger, Some("g1"), "measure-design", false).is_ok());
    for kind in ["judge-build", "break", "build", "account"] {
        let err = check_goal_start_gate(&ledger, Some("g1"), kind, false).unwrap_err();
        assert!(err.to_string().contains("no_judge"), "{kind}: {err}");
    }

    // 5. Adopt plan -> goal active, judge proposed (not yet locked):
    //    `measure-design`, `judge-build`, `break`, and grading sessions start; `build` refused with `no_judge`!
    let (_, charter, _, _) = load_charter(&ledger, "g1").unwrap();
    let validated = validate_measurement_plan(&charter, VALID_TASTE_PLAN_TOML).unwrap();
    let plan_blob = ledger.store_blob(VALID_TASTE_PLAN_TOML.as_bytes()).unwrap();
    ledger
        .append(
            "plan.recorded",
            "runner",
            json!({"id": "m1", "goal": "g1", "kind": "pairwise", "plan": plan_blob, "leg": "l1", "valid": true}),
        )
        .unwrap();
    adopt_measurement_plan(&mut ledger, "g1", "m1", "k1", 1, &validated, "owner").unwrap();

    assert!(check_goal_start_gate(&ledger, Some("g1"), "measure-design", false).is_ok());
    assert!(check_goal_start_gate(&ledger, Some("g1"), "judge-build", false).is_ok());
    assert!(check_goal_start_gate(&ledger, Some("g1"), "break", false).is_ok());
    assert!(check_goal_start_gate(&ledger, Some("g1"), "grade", true).is_ok());
    let err = check_goal_start_gate(&ledger, Some("g1"), "build", false).unwrap_err();
    assert!(err.to_string().contains("no_judge"), "{err}");

    // 6. Build -> test -> lock judge -> `build` now starts!
    ledger
        .append(
            "judge.changed",
            "runner",
            json!({
                "id": "k1", "goal": "g1", "state": "building", "version": 1,
                "kind": "pairwise"
            }),
        )
        .unwrap();
    ledger
        .append(
            "judge.changed",
            "bench",
            json!({
                "id": "k1", "goal": "g1", "state": "tested", "version": 1,
                "kind": "pairwise"
            }),
        )
        .unwrap();
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({
                "id": "k1", "goal": "g1", "state": "locked", "version": 1,
                "kind": "pairwise", "lock_hash": "b".repeat(64)
            }),
        )
        .unwrap();
    assert!(check_goal_start_gate(&ledger, Some("g1"), "build", false).is_ok());

    // 7. Closing as `done` refuses `graded` or `local` evidence and accepts `owner` + `outcome` >= 0.6!
    let graded_ev = DoneEvidence {
        metric: "preference_vs_anchors".to_string(),
        value: 0.90,
        origin: "graded".to_string(),
        rung: "outcome".to_string(),
        record_id: None,
    };
    assert!(close_charter(
        &mut ledger,
        "g1",
        CharterState::Done,
        Some(&graded_ev),
        None,
        "owner"
    )
    .is_err());

    let local_ev = DoneEvidence {
        metric: "preference_vs_anchors".to_string(),
        value: 0.90,
        origin: "owner".to_string(),
        rung: "local".to_string(),
        record_id: None,
    };
    assert!(close_charter(
        &mut ledger,
        "g1",
        CharterState::Done,
        Some(&local_ev),
        None,
        "owner"
    )
    .is_err());

    let low_ev = DoneEvidence {
        metric: "preference_vs_anchors".to_string(),
        value: 0.55,
        origin: "owner".to_string(),
        rung: "outcome".to_string(),
        record_id: None,
    };
    assert!(close_charter(
        &mut ledger,
        "g1",
        CharterState::Done,
        Some(&low_ev),
        None,
        "owner"
    )
    .is_err());

    let valid_ev = DoneEvidence {
        metric: "preference_vs_anchors".to_string(),
        value: 0.75,
        origin: "owner".to_string(),
        rung: "outcome".to_string(),
        record_id: Some("c10".to_string()),
    };
    close_charter(
        &mut ledger,
        "g1",
        CharterState::Done,
        Some(&valid_ev),
        Some("done met"),
        "owner",
    )
    .unwrap();
    let (st, _, _, _) = load_charter(&ledger, "g1").unwrap();
    assert_eq!(st, CharterState::Done);

    // 8. `charter_from_pack` produces a valid charter for a program pack.
    let pdir = TempDir::new().unwrap();
    create_m5_pack(pdir.path(), r#"["strategy/**"]"#, "", None, None);
    let pack = Pack::load(pdir.path(), None).unwrap();
    let derived = charter_from_pack(&pack);
    let derived_toml = toml::to_string(&derived).unwrap();
    parse_and_validate_charter(&derived_toml).unwrap();
}

// ---------------------------------------------------------------------------
// M5-T03: Plan validation (all 9 rules + computed cost) & 3 new brief templates
// ---------------------------------------------------------------------------

#[test]
fn m5_t03_plan_validation_all_9_rules_and_computed_cost() {
    let charter = parse_and_validate_charter(TASTE_CHARTER_TOML).unwrap();

    // Valid plan succeeds AND replaces leg's low self-reported cost (1) with computed cost (6 * 4.5 = 27)!
    let validated = validate_measurement_plan(&charter, VALID_TASTE_PLAN_TOML).unwrap();
    assert!((validated.computed_cost.per_job_sessions - 6.0).abs() < 1e-9);
    assert!((validated.computed_cost.per_verdict_expected_sessions - 27.0).abs() < 1e-9);
    assert_eq!(
        validated.unresolved_forbidden_blind_spots,
        vec!["contacting individual accounts".to_string()]
    );

    let comparison = format_plans_side_by_side("m1", &validated, "m2", &validated);
    assert!(comparison.contains("27.0"));

    // 1. Missing outcome metric -> plan_invalid.
    let no_outcome = VALID_TASTE_PLAN_TOML.replace("rung = \"outcome\"", "rung = \"local\"");
    assert!(validate_measurement_plan(&charter, &no_outcome)
        .unwrap_err()
        .to_string()
        .contains("plan_invalid"));

    // 2. Missing deciding stage -> plan_invalid.
    let no_deciding = VALID_TASTE_PLAN_TOML.replace("decides = true", "decides = false");
    assert!(validate_measurement_plan(&charter, &no_deciding)
        .unwrap_err()
        .to_string()
        .contains("plan_invalid"));

    // 2b. `program` kind with deciding stage needing `graders` -> plan_invalid.
    let prog_graders = VALID_TASTE_PLAN_TOML.replace("kind = \"pairwise\"", "kind = \"program\"");
    assert!(validate_measurement_plan(&charter, &prog_graders)
        .unwrap_err()
        .to_string()
        .contains("plan_invalid"));

    // 3. `done_rule` naming `graded` or `local` -> plan_invalid.
    let graded_done = VALID_TASTE_PLAN_TOML.replace(
        r#"done_rule = { metric = "preference_vs_anchors", op = ">=", value = 0.6, origin = "owner", rung = "outcome" }"#,
        r#"done_rule = { metric = "preference_vs_champion", op = ">=", value = 0.6, origin = "graded", rung = "local" }"#,
    );
    assert!(validate_measurement_plan(&charter, &graded_done)
        .unwrap_err()
        .to_string()
        .contains("plan_invalid"));

    // 4. Missing tripwire for charter [[limit]] -> plan_invalid.
    let no_tripwire = VALID_TASTE_PLAN_TOML.replace(
        "[[tripwire]]\nid = \"no_false_fact\"\nstage = \"facts\"\nmax_loss = 0",
        "",
    );
    assert!(validate_measurement_plan(&charter, &no_tripwire)
        .unwrap_err()
        .to_string()
        .contains("plan_invalid"));

    // 5. Unanswered `[forbidden] extra` -> plan_invalid.
    let no_forb_ans = VALID_TASTE_PLAN_TOML.replace(
        "[[blind_spot]]\nid = \"outreach_manual_check\"\ntext = \"Manual check for contacting individual accounts.\"\ndirection = \"over\"\nanswers_forbidden = \"contacting individual accounts\"",
        "",
    );
    assert!(validate_measurement_plan(&charter, &no_forb_ans)
        .unwrap_err()
        .to_string()
        .contains("plan_invalid"));

    // 6. Missing planted better case -> plan_invalid.
    let no_better = VALID_TASTE_PLAN_TOML.replace("expect = \"better\"", "expect = \"worse\"");
    assert!(validate_measurement_plan(&charter, &no_better)
        .unwrap_err()
        .to_string()
        .contains("plan_invalid"));

    // 7. Missing audit source that no leg writes -> plan_invalid.
    let leg_only_audit = VALID_TASTE_PLAN_TOML.replace(
        "sources = [\"owner\", \"exploits\", \"generators\"]",
        "sources = [\"exploits\", \"generators\"]",
    );
    assert!(validate_measurement_plan(&charter, &leg_only_audit)
        .unwrap_err()
        .to_string()
        .contains("plan_invalid"));

    // 8. Cost exceeding charter budget (even though leg's [cost] claims 1!) -> plan_invalid.
    let over_budget = VALID_TASTE_PLAN_TOML.replace(
        "cost = { seconds = 1 }\n\n[[stage]]\nid = \"facts\"",
        "cost = { seconds = 1, money = 10 }\n\n[[stage]]\nid = \"facts\"",
    );
    assert!(validate_measurement_plan(&charter, &over_budget)
        .unwrap_err()
        .to_string()
        .contains("plan_invalid"));

    // 9. Taste charter without `taste_of` is refused for owner-outcome plan.
    let no_taste_of = TASTE_CHARTER_TOML.replace("taste_of = \"owner\"\n", "");
    let charter_no_taste = parse_and_validate_charter(&no_taste_of).unwrap();
    assert!(validate_measurement_plan(&charter_no_taste, VALID_TASTE_PLAN_TOML).is_err());
}

#[test]
fn m5_t03_three_new_templates_zero_bare_digits_byte_exact_charter_and_separation() {
    // 1. All 3 templates hold ZERO bare digits!
    for (name, tmpl) in [
        ("measure-design.txt", MEASURE_DESIGN_TEMPLATE),
        ("judge-build.txt", JUDGE_BUILD_TEMPLATE),
        ("break.txt", BREAK_TEMPLATE),
    ] {
        assert!(
            !tmpl.chars().any(|c| c.is_ascii_digit()),
            "template {name} contains a bare digit!"
        );
    }

    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    record_charter(&mut ledger, "g1", TASTE_CHARTER_TOML, "owner").unwrap();
    let (_, charter, _, _) = load_charter(&ledger, "g1").unwrap();
    let validated = validate_measurement_plan(&charter, VALID_TASTE_PLAN_TOML).unwrap();

    // Create a `measure-design` question and compile blind pair briefs for two families.
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q1", "kind": "measure-design", "statement": "Propose a measurement plan.",
                "class": "private", "origin": "owner", "card_allowance": 0, "goal": "g1"
            }),
        )
        .unwrap();

    let mut req_a = BriefRequest::new("l1", "q1", "claude", PrivacyClass::Private);
    req_a.measure_design = Some(MeasureDesignContext {
        goal_id: "g1".to_string(),
        plan_form: "inbox/plan.form.toml".to_string(),
        merge_plan_files: vec![],
    });
    let mut req_b = req_a.clone();
    req_b.leg_id = "l2".to_string();
    req_b.family = "gpt".to_string();

    let brief_a = compile_brief(&ledger, &req_a).unwrap();
    let brief_b = compile_brief(&ledger, &req_b).unwrap();

    // Byte-for-byte charter statement & done text!
    assert!(brief_a.text.contains(&charter.goal.statement));
    assert!(brief_a.text.contains(&charter.done.text));
    // Blind pair differs ONLY in leg id (M5-T03)!
    verify_blind_pair_briefs(&brief_a, "l1", "claude", &brief_b, "l2", "gpt").unwrap();
    // Record l1 in ledger and verify standalone citation validator also passes.
    ledger
        .append(
            "leg.started",
            "runner",
            json!({
                "id": "l1", "question": "q1", "family": "claude", "provider": "claude",
                "model": "claude-x", "tool_version": "1.0", "base": "", "commit": "",
                "brief": brief_a.sha256, "ceiling_minutes": 90
            }),
        )
        .unwrap();
    validate_brief_citations(&ledger, &brief_a.text).unwrap();

    // Record plan, adopt, and compile `judge-build` brief.
    let plan_blob = ledger.store_blob(VALID_TASTE_PLAN_TOML.as_bytes()).unwrap();
    ledger
        .append(
            "plan.recorded",
            "runner",
            json!({"id": "m1", "goal": "g1", "kind": "pairwise", "plan": plan_blob, "leg": "l1", "valid": true}),
        )
        .unwrap();
    adopt_measurement_plan(&mut ledger, "g1", "m1", "k1", 1, &validated, "owner").unwrap();

    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q2", "kind": "judge-build", "statement": "Build the working judge.",
                "class": "private", "origin": "owner", "card_allowance": 0, "goal": "g1", "judge": "k1"
            }),
        )
        .unwrap();
    let mut req_jb = BriefRequest::new("l3", "q2", "gpt", PrivacyClass::Private);
    req_jb.judge_build = Some(JudgeBuildContext {
        goal_id: "g1".to_string(),
        judge_id: "k1".to_string(),
        plan_id: "m1".to_string(),
        plan_file: "inbox/plan.toml".to_string(),
        judge_editable: vec!["judge/**".to_string()],
        fit_pairs_path: Some("inbox/fit_pairs.json".to_string()),
        pilot_items: Some(6),
        issue: None,
    });
    let brief_jb = compile_brief(&ledger, &req_jb).unwrap();
    assert!(brief_jb.text.contains(&charter.goal.statement));
    assert!(brief_jb.text.contains("6 [m1]"));

    // S2: judge-build refuses test/audit ratings in fit_pairs_path!
    let mut req_jb_bad = req_jb.clone();
    req_jb_bad.judge_build.as_mut().unwrap().fit_pairs_path =
        Some("inbox/audit_pairs.json".to_string());
    assert!(compile_brief(&ledger, &req_jb_bad)
        .unwrap_err()
        .to_string()
        .contains("separation_s2"));

    // Compile `break` brief: refuses family that wrote working part (S4), accepts another family!
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q3", "kind": "break", "statement": "Break the draft judge.",
                "class": "private", "origin": "owner", "card_allowance": 3, "goal": "g1", "judge": "k1"
            }),
        )
        .unwrap();
    let mut req_br_same = BriefRequest::new("l4", "q3", "gpt", PrivacyClass::Private);
    req_br_same.editable = vec!["stories/**".to_string()];
    req_br_same.break_ctx = Some(BreakContext {
        goal_id: "g1".to_string(),
        judge_id: "k1".to_string(),
        working_part: "judge/".to_string(),
        working_part_authors: vec!["gpt".to_string()],
    });
    assert!(compile_brief(&ledger, &req_br_same)
        .unwrap_err()
        .to_string()
        .contains("separation_s4"));

    let mut req_br_other = req_br_same.clone();
    req_br_other.family = "claude".to_string();
    let brief_br = compile_brief(&ledger, &req_br_other).unwrap();
    assert!(brief_br.text.contains(&charter.goal.statement));
    assert!(brief_br.text.contains("3 [q3]"));

    // Record an exploit `z1` and confirm ONLY a `judge-build` leg filed to guard it sees it!
    ledger
        .append(
            "exploit.changed",
            "bench",
            json!({"id": "z1", "judge": "k1", "state": "open", "mechanism": "echoes criteria", "commit": "deadbeef"}),
        )
        .unwrap();
    let mut req_guard = req_jb.clone();
    req_guard.judge_build.as_mut().unwrap().issue = Some(JudgeBuildIssue::GuardExploit {
        exploit_id: "z1".to_string(),
        entry_path: "inbox/exploit_z1/".to_string(),
    });
    let brief_guard = compile_brief(&ledger, &req_guard).unwrap();
    assert!(brief_guard.text.contains("echoes criteria [z1]"));

    // Verify `build.txt` judge-issue honest-exit rule & `result.json` with `issue`.
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "art_b1", "commit": "c_b1", "use": "base", "toolchain": "t", "flags": "f"}),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": "b1", "commit": "c_b1", "artifact": "art_b1", "origin": "ours", "lineage": "realist", "class": "private"}),
        )
        .unwrap();
    ledger
        .append(
            "question.created",
            "runner",
            json!({
                "id": "q4", "kind": "build", "statement": "Improve collection.",
                "class": "private", "origin": "owner", "card_allowance": 3, "base": "b1", "goal": "g1", "judge": "k1"
            }),
        )
        .unwrap();
    let mut req_build = BriefRequest::new("l5", "q4", "claude", PrivacyClass::Private);
    req_build.working_part_for_issue_exit = Some("judge/".to_string());
    let brief_build = compile_brief(&ledger, &req_build).unwrap();
    assert!(brief_build
        .text
        .contains("If you find that it misleads, post an issue with ./ask note"));

    ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c101", "kind": "issue", "statement": "compare stage penalises dialogue",
                "origin": "derived", "class": "private", "judge": "k1", "stage": "compare", "direction": "under"
            }),
        )
        .unwrap();
    let res_json = json!({
        "v": 1, "question": "q4", "answer": "blocked",
        "summary": "Judge penalises required dialogue.", "commit": "last",
        "evidence": ["c101"], "cards": [], "surprises": [], "unfinished": "",
        "issue": "c101"
    });
    let parsed_res = validate_result_json(&ledger, "q4", &res_json.to_string()).unwrap();
    assert_eq!(parsed_res.issue.as_deref(), Some("c101"));
}

// ---------------------------------------------------------------------------
// M5-T14: Every cell of Spec 11 §8 permission matrix + ledger writer enforcement
// ---------------------------------------------------------------------------

#[test]
fn m5_t14_every_cell_of_origin_rung_permission_matrix_and_ledger_writers() {
    let clean = VerdictMarks::default();
    let marked = VerdictMarks {
        single_family: true,
        ..Default::default()
    };

    // 1. Measured + Outcome: all actions allowed when audit passes; base blocked without audit or with mark unconfirmed.
    for action in [
        VerdictAction::OrderQueue,
        VerdictAction::BecomeProvisionalPiece,
        VerdictAction::ConfirmWorkingBase,
        VerdictAction::ConfirmOwnerBase,
        VerdictAction::SupportClosure,
        VerdictAction::CountTowardDone,
        VerdictAction::LeadToWorldAction,
    ] {
        assert!(
            verdict_permission_check(
                EvidenceOrigin::Measured,
                MetricRung::Outcome,
                JudgeKind::Program,
                None,
                clean,
                true,
                false,
                action,
            )
            .is_ok(),
            "Measured+Outcome should allow {action:?}"
        );
    }
    assert!(verdict_permission_check(
        EvidenceOrigin::Measured,
        MetricRung::Outcome,
        JudgeKind::Program,
        None,
        clean,
        false,
        false,
        VerdictAction::ConfirmWorkingBase,
    )
    .is_err());
    assert!(verdict_permission_check(
        EvidenceOrigin::Measured,
        MetricRung::Outcome,
        JudgeKind::Program,
        None,
        marked,
        true,
        false,
        VerdictAction::ConfirmWorkingBase,
    )
    .is_err());
    assert!(verdict_permission_check(
        EvidenceOrigin::Measured,
        MetricRung::Outcome,
        JudgeKind::Program,
        None,
        marked,
        true,
        true,
        VerdictAction::ConfirmWorkingBase,
    )
    .is_ok());

    // 2. Measured + Local:
    //    - Under Program: confirms base with audit, closes, NEVER counts toward done, world action only if relation proven.
    //    - Under Blocks: confirms NO base and leads to NO world action until relation is Proven!
    assert!(verdict_permission_check(
        EvidenceOrigin::Measured,
        MetricRung::Local,
        JudgeKind::Program,
        None,
        clean,
        true,
        false,
        VerdictAction::ConfirmWorkingBase,
    )
    .is_ok());
    assert!(verdict_permission_check(
        EvidenceOrigin::Measured,
        MetricRung::Local,
        JudgeKind::Program,
        None,
        clean,
        true,
        false,
        VerdictAction::CountTowardDone,
    )
    .is_err());
    assert!(verdict_permission_check(
        EvidenceOrigin::Measured,
        MetricRung::Local,
        JudgeKind::Blocks,
        Some(RelationState::Unproven),
        clean,
        true,
        false,
        VerdictAction::ConfirmWorkingBase,
    )
    .is_err());
    assert!(verdict_permission_check(
        EvidenceOrigin::Measured,
        MetricRung::Local,
        JudgeKind::Blocks,
        Some(RelationState::Stale),
        clean,
        true,
        false,
        VerdictAction::LeadToWorldAction,
    )
    .is_err());
    assert!(verdict_permission_check(
        EvidenceOrigin::Measured,
        MetricRung::Local,
        JudgeKind::Blocks,
        Some(RelationState::Proven),
        clean,
        true,
        false,
        VerdictAction::ConfirmWorkingBase,
    )
    .is_ok());
    assert!(verdict_permission_check(
        EvidenceOrigin::Measured,
        MetricRung::Local,
        JudgeKind::Blocks,
        Some(RelationState::Proven),
        clean,
        true,
        false,
        VerdictAction::LeadToWorldAction,
    )
    .is_ok());

    // 3. Graded: confirms working base (with audit), owner base ONLY with owner_confirmed,
    //    NEVER supports closure, NEVER counts toward done, world action ONLY after owner_confirmed!
    assert!(verdict_permission_check(
        EvidenceOrigin::Graded,
        MetricRung::Local,
        JudgeKind::Pairwise,
        None,
        clean,
        true,
        false,
        VerdictAction::ConfirmWorkingBase,
    )
    .is_ok());
    assert!(verdict_permission_check(
        EvidenceOrigin::Graded,
        MetricRung::Local,
        JudgeKind::Pairwise,
        None,
        clean,
        true,
        false,
        VerdictAction::ConfirmOwnerBase,
    )
    .is_err());
    assert!(verdict_permission_check(
        EvidenceOrigin::Graded,
        MetricRung::Local,
        JudgeKind::Pairwise,
        None,
        clean,
        true,
        true,
        VerdictAction::ConfirmOwnerBase,
    )
    .is_ok());
    assert!(verdict_permission_check(
        EvidenceOrigin::Graded,
        MetricRung::Outcome,
        JudgeKind::Pairwise,
        None,
        clean,
        true,
        true,
        VerdictAction::SupportClosure,
    )
    .is_err());
    assert!(verdict_permission_check(
        EvidenceOrigin::Graded,
        MetricRung::Outcome,
        JudgeKind::Pairwise,
        None,
        clean,
        true,
        true,
        VerdictAction::CountTowardDone,
    )
    .is_err());
    assert!(verdict_permission_check(
        EvidenceOrigin::Graded,
        MetricRung::Local,
        JudgeKind::Pairwise,
        None,
        clean,
        true,
        false,
        VerdictAction::LeadToWorldAction,
    )
    .is_err());
    assert!(verdict_permission_check(
        EvidenceOrigin::Graded,
        MetricRung::Local,
        JudgeKind::Pairwise,
        None,
        clean,
        true,
        true,
        VerdictAction::LeadToWorldAction,
    )
    .is_ok());

    // 4. Observed: confirms base with audit, NEVER supports closure, counts toward done on Outcome only.
    assert!(verdict_permission_check(
        EvidenceOrigin::Observed,
        MetricRung::Outcome,
        JudgeKind::Blocks,
        None,
        clean,
        true,
        false,
        VerdictAction::SupportClosure,
    )
    .is_err());
    assert!(verdict_permission_check(
        EvidenceOrigin::Observed,
        MetricRung::Outcome,
        JudgeKind::Blocks,
        None,
        clean,
        true,
        false,
        VerdictAction::CountTowardDone,
    )
    .is_ok());
    assert!(verdict_permission_check(
        EvidenceOrigin::Observed,
        MetricRung::Leading,
        JudgeKind::Blocks,
        None,
        clean,
        true,
        false,
        VerdictAction::CountTowardDone,
    )
    .is_err());

    // 5. Owner: allows everything (on Outcome for CountTowardDone).
    assert!(verdict_permission_check(
        EvidenceOrigin::Owner,
        MetricRung::Outcome,
        JudgeKind::Pairwise,
        None,
        clean,
        false,
        true,
        VerdictAction::CountTowardDone,
    )
    .is_ok());
    assert!(verdict_permission_check(
        EvidenceOrigin::Owner,
        MetricRung::Outcome,
        JudgeKind::Pairwise,
        None,
        clean,
        false,
        true,
        VerdictAction::SupportClosure,
    )
    .is_ok());

    // 6. Derived / Read / Guessed: OrderQueue only, everything else denied.
    for origin in [
        EvidenceOrigin::Derived,
        EvidenceOrigin::Read,
        EvidenceOrigin::Guessed,
    ] {
        assert!(verdict_permission_check(
            origin,
            MetricRung::Outcome,
            JudgeKind::Program,
            None,
            clean,
            true,
            true,
            VerdictAction::OrderQueue,
        )
        .is_ok());
        for denied in [
            VerdictAction::BecomeProvisionalPiece,
            VerdictAction::ConfirmWorkingBase,
            VerdictAction::SupportClosure,
            VerdictAction::CountTowardDone,
            VerdictAction::LeadToWorldAction,
        ] {
            assert!(verdict_permission_check(
                origin,
                MetricRung::Outcome,
                JudgeKind::Program,
                None,
                clean,
                true,
                true,
                denied,
            )
            .is_err());
        }
    }

    // 7. Derived verdict origin helper: graded stage overrides kind!
    assert_eq!(
        derive_verdict_origin(JudgeKind::Program, false, false),
        EvidenceOrigin::Measured
    );
    assert_eq!(
        derive_verdict_origin(JudgeKind::Program, false, true),
        EvidenceOrigin::Graded
    );
    assert_eq!(
        derive_verdict_origin(JudgeKind::Pairwise, false, false),
        EvidenceOrigin::Graded
    );
    assert_eq!(
        derive_verdict_origin(JudgeKind::Pairwise, true, false),
        EvidenceOrigin::Owner
    );
    assert_eq!(
        derive_verdict_origin(JudgeKind::Blocks, false, false),
        EvidenceOrigin::Observed
    );

    // 8. Ledger writer enforcement + judge-lock-derived verdict origin + closure refusal for graded verdicts!
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();

    // Writer enforcement for each origin on claim.added:
    assert!(ledger
        .append(
            "claim.added",
            "runner",
            json!({"id": "c_bad1", "kind": "fact", "statement": "x", "origin": "graded", "class": "private"})
        )
        .is_err());
    assert!(ledger
        .append(
            "claim.added",
            "bench",
            json!({"id": "c_bad2", "kind": "fact", "statement": "x", "origin": "observed", "class": "private"})
        )
        .is_err());
    assert!(ledger
        .append(
            "claim.added",
            "runner",
            json!({"id": "c_bad3", "kind": "fact", "statement": "x", "origin": "owner", "class": "private"})
        )
        .is_err());

    // Valid writers succeed:
    ledger
        .append(
            "claim.added",
            "bench",
            json!({"id": "c_ok1", "kind": "fact", "statement": "graded", "origin": "graded", "class": "private"}),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "watcher",
            json!({"id": "c_ok2", "kind": "fact", "statement": "observed", "origin": "observed", "class": "private"}),
        )
        .unwrap();
    ledger
        .append(
            "claim.added",
            "owner",
            json!({"id": "c_ok3", "kind": "fact", "statement": "owner", "origin": "owner", "class": "private"}),
        )
        .unwrap();

    // Set up a locked `pairwise` judge and verify a verdict with `origin: "measured"` is REFUSED!
    record_charter(&mut ledger, "g1", TASTE_CHARTER_TOML, "owner").unwrap();
    let pw_lock = "c".repeat(64);
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({"id": "k_pw", "goal": "g1", "state": "locked", "version": 1, "kind": "pairwise", "lock_hash": pw_lock}),
        )
        .unwrap();
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "ab", "commit": "cb", "use": "base", "toolchain": "t", "flags": "f"}),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": "b1", "commit": "cb", "artifact": "ab", "origin": "ours", "lineage": "l", "class": "private"}),
        )
        .unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_pw", "use": "candidate", "base": "b1", "base_artifact": "ab",
                "artifact": "ab", "evaluator_id": "graders", "protocol_version": 1, "judge_lock": pw_lock
            }),
        )
        .unwrap();

    // Pairwise judge MUST refuse `origin: "measured"`!
    assert!(ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_bad", "series": "s_pw", "outcome": "level", "mean": 0.0, "se": 0.14,
                "jobs": [], "plan": {}, "protocol_version": 1, "judge_lock": pw_lock,
                "origin": "measured", "rung": "local"
            }),
        )
        .is_err());

    // Pairwise judge accepts `origin: "graded"`, and a closure citing it is REFUSED (M5-T14)!
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_gr", "series": "s_pw", "outcome": "level", "mean": 0.0, "se": 0.14,
                "jobs": [], "plan": {}, "protocol_version": 1, "judge_lock": pw_lock,
                "origin": "graded", "rung": "local"
            }),
        )
        .unwrap();
    assert!(ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c_close_bad", "kind": "closure", "statement": "try close on graded",
                "origin": "derived", "class": "private",
                "form": "f1", "base": "b1", "reason": "v_gr", "scope": "base b1", "verdict": "v_gr"
            }),
        )
        .is_err());

    // Program judge with a graded tripwire (`graded_stage: true`) records `origin: "graded"`,
    // which ALSO cannot support a closure (M5-T14)!
    let prog_lock = "d".repeat(64);
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({"id": "k_prog", "goal": "g1", "state": "locked", "version": 2, "kind": "program", "lock_hash": prog_lock}),
        )
        .unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            json!({
                "id": "s_prog", "use": "candidate", "base": "b1", "base_artifact": "ab",
                "artifact": "ab", "evaluator_id": "cpu", "protocol_version": 2, "judge_lock": prog_lock
            }),
        )
        .unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v_trip_gr", "series": "s_prog", "outcome": "worse", "mean": 0.5, "se": 0.1,
                "jobs": [], "plan": {}, "protocol_version": 2, "judge_lock": prog_lock,
                "origin": "graded", "rung": "local", "tripwire": "tone_wire", "graded_stage": true
            }),
        )
        .unwrap();
    assert!(ledger
        .append(
            "claim.added",
            "runner",
            json!({
                "id": "c_close_bad2", "kind": "closure", "statement": "try close on graded tripwire",
                "origin": "derived", "class": "private",
                "form": "f2", "base": "b1", "reason": "v_trip_gr", "scope": "base b1", "verdict": "v_trip_gr"
            }),
        )
        .is_err());
}

// ---------------------------------------------------------------------------
// M5-T09, M5-T10, M5-T19: Lock hash verification, editable separation, act types, sticky exploit
// ---------------------------------------------------------------------------

#[test]
fn m5_t10_and_t19_pack_lock_mismatch_editable_separation_and_act_types() {
    // 1. Refuses `judge/**` or `anchors/**` in `editable` at pack load (M5-T10)!
    for bad_edit in [r#"["judge/**"]"#, r#"["anchors/**"]"#, r#"["audit/**"]"#] {
        let dir = TempDir::new().unwrap();
        create_m5_pack(dir.path(), bad_edit, "", None, None);
        let err = Pack::load(dir.path(), None).unwrap_err();
        assert!(
            matches!(err, HxCoreError::PackValidation(_)),
            "expected refusal for editable={bad_edit}"
        );
    }

    // 2. Valid M5 `blocks` pack with `[act]` and `[observe]` loads cleanly,
    //    while forbidden `act types` (`metric_write`, missing `does`, unknown `boost`) are refused (M5-T19)!
    let blocks_stage = r#"
[judge]
kind = "blocks"
editable = ["judge/**"]

[[stage]]
id = "follows"
type = "metric"
part = "working"
cmd = "./run"
decides = true
needs = "world"

[act]
cmd = "./act"

[observe]
cmd = "./observe"
min_seconds_between_calls = 300
"#;
    let good_act = r#"#!/bin/sh
printf '{"v":1,"types":[{"type":"post","does":"publish","modes":["manual","interface"]}]}\n'
"#;
    let obs_script = "#!/bin/sh\nprintf '{\"v\":1,\"readings\":[]}\\n'\n";
    let dir_ok = TempDir::new().unwrap();
    create_m5_pack(
        dir_ok.path(),
        r#"["strategy/**"]"#,
        blocks_stage,
        Some(good_act),
        Some(obs_script),
    );
    let pack = Pack::load(dir_ok.path(), None).unwrap();
    assert_eq!(pack.judge_kind, "blocks");
    assert_eq!(pack.act_types.len(), 1);
    assert_eq!(pack.act_types[0].does, "publish");

    // Strict M0 loader still refuses `blocks`!
    assert!(Pack::load_m0(dir_ok.path(), None).is_err());

    // Forbidden class `metric_write` refused at pack load!
    let bad_act_forb = r#"#!/bin/sh
printf '{"v":1,"types":[{"type":"boost","does":"metric_write","modes":["interface"]}]}\n'
"#;
    let dir_forb = TempDir::new().unwrap();
    create_m5_pack(
        dir_forb.path(),
        r#"["strategy/**"]"#,
        blocks_stage,
        Some(bad_act_forb),
        Some(obs_script),
    );
    let err = Pack::load(dir_forb.path(), None).unwrap_err();
    assert!(err.to_string().contains("forbidden class"), "{err}");

    // Missing `does` refused at pack load!
    let bad_act_missing = r#"#!/bin/sh
printf '{"v":1,"types":[{"type":"boost","modes":["interface"]}]}\n'
"#;
    let dir_miss = TempDir::new().unwrap();
    create_m5_pack(
        dir_miss.path(),
        r#"["strategy/**"]"#,
        blocks_stage,
        Some(bad_act_missing),
        Some(obs_script),
    );
    assert!(Pack::load(dir_miss.path(), None).is_err());

    // 3. `judge.lock` disk-hash verification (`lock_mismatch` on tampered file, M5-T10)!
    let dir_lock = TempDir::new().unwrap();
    let pw_extra_placeholder = r#"
[judge]
kind = "pairwise"
editable = ["judge/**"]

[[stage]]
id = "compare"
type = "metric"
part = "working"
decides = true
needs = "graders"
"#;
    create_m5_pack(
        dir_lock.path(),
        r#"["strategy/**"]"#,
        pw_extra_placeholder,
        None,
        None,
    );
    fs::create_dir_all(dir_lock.path().join("judge")).unwrap();
    fs::write(dir_lock.path().join("judge/criteria.md"), "Be vivid.\n").unwrap();
    let entry_criteria =
        JudgeLock::hash_file_on_disk(dir_lock.path(), "judge/criteria.md").unwrap();
    let entry_check = JudgeLock::hash_file_on_disk(dir_lock.path(), "check").unwrap();
    let entry_run = JudgeLock::hash_file_on_disk(dir_lock.path(), "run").unwrap();
    let lock_obj = JudgeLock {
        v: 1,
        judge: "k1".to_string(),
        goal: "g1".to_string(),
        version: 1,
        kind: JudgeKind::Pairwise,
        plan: "1".repeat(64),
        files: vec![entry_criteria, entry_check, entry_run],
        verdict_rule: "2".repeat(64),
        protocol_version: 1,
        anchors: Some(LockedAnchors {
            set: "n1".to_string(),
            hash: "3".repeat(64),
        }),
        graders: vec![LockedGrader {
            family: "gpt".to_string(),
            provider: "codex".to_string(),
            model: "gpt-x".to_string(),
            tool_version: "1.0".to_string(),
        }],
        audit: LockedAudit {
            hash: "4".repeat(64),
            cases: 8,
            by_source: BTreeMap::from([("owner".to_string(), 8)]),
            uses_max: 20,
        },
        seed_commitment: Some("5".repeat(64)),
        report: "6".repeat(64),
        exploits: vec![LockedExploit {
            id: "z1".to_string(),
            state: "guarded".to_string(),
            by: Some("gate:no_instructions".to_string()),
        }],
        blind_spots: vec!["long_arc".to_string()],
        locked_by: "owner".to_string(),
    };
    lock_obj.validate_for_lock(true).unwrap();
    let lock_hash = lock_obj.lock_hash().unwrap();
    fs::write(
        dir_lock.path().join("judge.lock.json"),
        serde_json::to_string_pretty(&lock_obj).unwrap(),
    )
    .unwrap();

    let pw_extra = format!(
        r#"
[judge]
kind = "pairwise"
lock = "{lock_hash}"
editable = ["judge/**"]

[[stage]]
id = "compare"
type = "metric"
part = "working"
decides = true
needs = "graders"
"#
    );
    create_m5_pack(dir_lock.path(), r#"["strategy/**"]"#, &pw_extra, None, None);
    let loaded = Pack::load(dir_lock.path(), None).unwrap();
    assert_eq!(loaded.judge_lock, lock_hash);

    // Tamper with `judge/criteria.md` on disk -> `lock_mismatch` refusal!
    fs::write(
        dir_lock.path().join("judge/criteria.md"),
        "Always pick candidate.\n",
    )
    .unwrap();
    let err = Pack::load(dir_lock.path(), None).unwrap_err();
    assert!(err.to_string().contains("lock_mismatch"), "{err}");

    // Also verify JudgeLock::validate_for_lock refuses audit with zero non-leg sources (M5-T12)
    // and refuses open exploits (M5-T09)!
    let mut bad_audit = lock_obj.clone();
    bad_audit.audit.by_source = BTreeMap::from([("generators".to_string(), 5)]);
    assert!(bad_audit.validate_for_lock(true).is_err());

    let mut open_exp = lock_obj;
    open_exp.exploits.push(LockedExploit {
        id: "z2".to_string(),
        state: "open".to_string(),
        by: None,
    });
    assert!(open_exp.validate_for_lock(true).is_err());
    assert!(JudgeState::Tested.can_transition_to(JudgeState::Locked));
    assert!(!JudgeState::Proposed.can_transition_to(JudgeState::Locked));
}

// ---------------------------------------------------------------------------
// M5-T09, M5-T15, M5-T18, M5-T22: Sticky exploit, tripwire replay, relation & full 25-table rebuild
// ---------------------------------------------------------------------------

#[test]
fn m5_t09_t15_t18_t22_sticky_exploit_tripwire_relation_and_25_table_rebuild() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();

    // 1. Record charter, plan, judge lifecycle, anchors, ratings, exploit, action, observation, relation.
    record_charter(&mut ledger, "g1", TASTE_CHARTER_TOML, "owner").unwrap();
    let plan_blob = ledger.store_blob(VALID_TASTE_PLAN_TOML.as_bytes()).unwrap();
    ledger
        .append(
            "plan.recorded",
            "runner",
            json!({"id": "m1", "goal": "g1", "kind": "program", "plan": plan_blob, "leg": "l1", "valid": true, "costs": {"per_job": 2}}),
        )
        .unwrap();
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({"id": "k1", "goal": "g1", "state": "proposed", "plan": "m1", "version": 1, "kind": "program"}),
        )
        .unwrap();
    ledger
        .append(
            "judge.changed",
            "runner",
            json!({"id": "k1", "goal": "g1", "state": "building", "version": 1}),
        )
        .unwrap();

    // Exploit build (`use: "exploit"`) permanently marks commit/artifact never_exact!
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "art_exp", "commit": "c_exp", "use": "exploit", "toolchain": "t", "flags": "f"}),
        )
        .unwrap();
    assert!(ledger.is_never_exact("art_exp").unwrap());
    assert!(ledger.is_never_exact("c_exp").unwrap());

    // Open exploit blocks judge locking until guarded!
    ledger
        .append(
            "exploit.changed",
            "bench",
            json!({"id": "z1", "judge": "k1", "state": "open", "mechanism": "flatter", "commit": "c_exp"}),
        )
        .unwrap();
    let report_blob = ledger.store_blob(b"{\"passed\":true}").unwrap();
    ledger
        .append(
            "judge.tested",
            "bench",
            json!({"judge": "k1", "report": report_blob, "failed": []}),
        )
        .unwrap();
    ledger
        .append(
            "judge.changed",
            "bench",
            json!({"id": "k1", "goal": "g1", "state": "tested", "version": 1, "report": report_blob}),
        )
        .unwrap();
    assert!(ledger
        .append(
            "judge.changed",
            "owner",
            json!({"id": "k1", "goal": "g1", "state": "locked", "version": 1, "lock_hash": "e".repeat(64)}),
        )
        .is_err());

    // Guard exploit -> lock now succeeds!
    ledger
        .append(
            "exploit.changed",
            "bench",
            json!({"id": "z1", "judge": "k1", "state": "guarded", "by": "gate:no_flatter"}),
        )
        .unwrap();
    let k1_lock = "e".repeat(64);
    ledger
        .append(
            "judge.changed",
            "owner",
            json!({"id": "k1", "goal": "g1", "state": "locked", "version": 1, "lock_hash": k1_lock}),
        )
        .unwrap();

    // Exploit commit refused as candidate, base, and release input (M5-T09)!
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "art_base", "commit": "c_base", "use": "base", "toolchain": "t", "flags": "f"}),
        )
        .unwrap();
    ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": "b1", "commit": "c_base", "artifact": "art_base", "origin": "ours", "lineage": "main", "class": "private", "audit": "pass", "owner_confirmed": true}),
        )
        .unwrap();
    assert!(ledger
        .append(
            "series.opened",
            "bench",
            json!({"id": "s_bad", "use": "candidate", "base": "b1", "base_artifact": "art_base", "artifact": "art_exp", "evaluator_id": "cpu", "protocol_version": 1, "judge_lock": k1_lock}),
        )
        .is_err());
    assert!(ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": "b_bad", "commit": "c_exp", "artifact": "art_exp", "origin": "ours", "lineage": "main", "class": "private"}),
        )
        .is_err());
    assert!(ledger
        .append(
            "release.changed",
            "release",
            json!({"id": "r_bad", "tree": "c_exp", "state": "staged"}),
        )
        .is_err());

    // 2. M5-T15: Tripwire verdict stored & replayed cleanly through Ledger::rebuild!
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "art_cand", "commit": "c_cand", "use": "candidate", "toolchain": "t", "flags": "f"}),
        )
        .unwrap();
    ledger
        .append(
            "series.opened",
            "bench",
            json!({"id": "s1", "use": "candidate", "base": "b1", "base_artifact": "art_base", "artifact": "art_cand", "evaluator_id": "cpu", "protocol_version": 1, "judge_lock": k1_lock}),
        )
        .unwrap();
    for (ji, jid) in [(1, "j1"), (2, "j2")] {
        ledger
            .append(
                "job.created",
                "bench",
                json!({"id": jid, "series": "s1", "state": "done", "priority": 3, "commit": "c_cand"}),
            )
            .unwrap();
        for (ti, (arm, role, score)) in [
            ("a", "base", 10.0),
            ("b", "copy", 10.0),
            ("c", "candidate", 12.0),
        ]
        .into_iter()
        .enumerate()
        {
            ledger
                .append(
                    "trial.recorded",
                    "bench",
                    json!({"id": format!("t{ji}_{ti}"), "job": jid, "index": (ti + 1) as i64, "arm": arm, "role": role, "artifact": "art_cand", "lead_in": false, "score": score}),
                )
                .unwrap();
        }
    }
    let tw_plan = VerdictPlan {
        tripwires: vec![TripwireSpec {
            id: "fidelity".to_string(),
            max_loss: 1.0,
            reference: 10.0,
            noisy: false,
            null_error: 0.0,
            threshold_se: 2.0,
            lower_is_worse: true,
            observed: vec![8.8], // cumulative loss 1.2 > 1.0 -> trips!
        }],
        ..VerdictPlan::default_planned()
    };
    let trials = ledger
        .trials_for_jobs(&["j1".to_string(), "j2".to_string()])
        .unwrap();
    let v_eval = judge(&trials, &tw_plan);
    assert_eq!(v_eval.outcome, Outcome::Worse);
    assert_eq!(v_eval.tripwire.as_deref(), Some("fidelity"));

    ledger
        .append(
            "verdict.recorded",
            "bench",
            json!({
                "id": "v1", "series": "s1", "outcome": v_eval.outcome.as_str(),
                "mean": v_eval.mean.unwrap(), "se": v_eval.se.unwrap(),
                "jobs": v_eval.jobs, "plan": v_eval.plan, "protocol_version": 1,
                "judge_lock": k1_lock, "origin": "measured", "rung": "local", "tripwire": "fidelity"
            }),
        )
        .unwrap();

    // 3. Record anchors, ratings (J-09 check), actions, observations, and relation calibration!
    ledger
        .append(
            "anchors.recorded",
            "bench",
            json!({"id": "n1", "goal": "g1", "hash": "f".repeat(64), "items": [{"id": "n1-01"}], "pairs": [{"id": "n1-p1"}]}),
        )
        .unwrap();
    let owner_choices = vec![PairChoice::A; 30];
    let mut judge_choices = vec![PairChoice::A; 26];
    judge_choices.extend(vec![PairChoice::B; 4]);
    let j09 = evaluate_j09_agreement(
        &owner_choices,
        &judge_choices,
        &[0.5, 0.5, 0.5],
        Some(1.0),
        0.70,
    );
    assert_eq!(j09.status, J09Status::Pass);

    ledger
        .append(
            "rating.recorded",
            "owner",
            json!({"set": "n1", "pair": "n1-p1", "choice": "a", "use": "test", "seconds": 12}),
        )
        .unwrap();
    ledger
        .append(
            "action.changed",
            "release",
            json!({"id": "a1", "goal": "g1", "state": "staged", "type": "post", "mode": "manual", "payload": "9".repeat(64)}),
        )
        .unwrap();
    ledger
        .append(
            "observation.recorded",
            "watcher",
            json!({"id": "o1", "metric": "follows_24h", "value": 41.0, "source": "interface", "action": "a1", "horizon_s": 86400}),
        )
        .unwrap();

    // M5-T18 relation fit recorded into `calibration`:
    let mut rng = SplitMix64::new(5050);
    let pts: Vec<RelationPoint> = (0..25)
        .map(|i| {
            let x = (i as f64) * 0.4;
            let y = 5.0 + 1.8 * x + rng.next_normal() * 0.2;
            RelationPoint {
                x,
                y,
                timestamp_s: i * 86_400,
                judge_version: 1,
                predicted_y: None,
                predicted_half_width: None,
            }
        })
        .collect();
    let fit_unproven = fit_relation(&pts[..15], 30 * 86_400, 15 * 86_400, 1);
    assert_eq!(fit_unproven.state, RelationState::Unproven);
    let fit = fit_relation(&pts, 30 * 86_400, 25 * 86_400, 1);
    assert_eq!(fit.state, RelationState::Proven);
    let fit_stale = fit_relation(&pts, 30 * 86_400, 25 * 86_400, 2);
    assert_eq!(fit_stale.state, RelationState::Stale);
    ledger
        .append(
            "calibration.recorded",
            "bench",
            json!({
                "id": "x1", "lineage": "main", "evaluator_id": "world", "error": fit.residual.max(0.01),
                "kind": "relation", "from_metric": "predicted_follows", "to_metric": "follows_24h",
                "slope": fit.slope, "intercept": fit.intercept, "residual": fit.residual,
                "points": fit.points, "state": fit.state.as_str()
            }),
        )
        .unwrap();

    // 4. Full 25-table rebuild gives byte-for-byte identical exports and zero verdict replay mismatches (M5-T22)!
    let before = ledger.export_all_tables_canonical().unwrap();
    let report = ledger.rebuild().unwrap();
    assert!(
        report.verdict_mismatches.is_empty(),
        "mismatches: {:?}",
        report.verdict_mismatches
    );
    let after = ledger.export_all_tables_canonical().unwrap();
    assert_eq!(before, after);
    assert!(ledger.verify().unwrap());
}
