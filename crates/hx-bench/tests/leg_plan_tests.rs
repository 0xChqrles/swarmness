//! A leg is told at `./ask check` that its plan could not be adopted, when no program measures a
//! limit of the charter (`11-goals-and-judges.md` §4.3, D56).

use std::fs;
use std::path::Path;

use hx_bench::filedrop::{
    DefaultFileDropHooks, FileDropAnswer, FileDropM5Policy, FileDropProcessor, FileDropRequest,
    LegFileDropContext,
};
use hx_bench::worker_zone::{create_leg_clone, seed_bare_repo_from_tree, WorkerZoneLayout};
use hx_core::{parse_and_validate_charter, record_charter, Ledger};
use serde_json::json;
use tempfile::TempDir;

const CHARTER: &str = r#"
[goal]
statement = "Make the toy score higher."

[done]
text = "The toy score is 1501 or more."

[budget]
quota_share = { claude = 0.5 }
owner_minutes_per_week = 30
money = 0
"#;

/// What `./ask check` answers a `measure-design` leg that wrote the plan of the toy pack and `more`.
fn check_plan(charter: &str, more: &str) -> FileDropAnswer {
    let toy = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/toy");
    let tmp = TempDir::new().unwrap();
    let git = tmp.path().join("source.git");
    let commit = seed_bare_repo_from_tree(&git, &toy.join("tree"), "base").unwrap();
    let mut ledger = Ledger::open(&tmp.path().join("home")).unwrap();
    record_charter(&mut ledger, "g1", charter, "owner").unwrap();
    let question = json!({"id": "q1", "kind": "measure-design", "statement": "Design the measure.",
        "class": "private", "card_allowance": 0, "origin": "owner", "goal": "g1"});
    ledger
        .append("question.created", "owner", question)
        .unwrap();
    let layout = WorkerZoneLayout::new(tmp.path().join("work"), &git);
    let clone = create_leg_clone(&layout, "l1", &commit, None, None).unwrap();
    let plan = fs::read_to_string(toy.join("plan.toml")).unwrap() + more;
    fs::write(clone.clone_dir.join("plan.toml"), plan).unwrap();
    let request = FileDropRequest::new("c1", "check", "q1");
    let request = serde_json::to_vec(&request).unwrap();
    fs::write(clone.outbox_dir.join("c1.json"), request).unwrap();
    let ctx = LegFileDropContext {
        leg_id: "l1".into(),
        question_id: "q1".into(),
        question_class: "private".into(),
        sealed_to: None,
        leg_family: "claude".into(),
        vendor_clearance: "private".into(),
        base_id: "b1".into(),
        base_commit: commit,
        card_allowance: 0,
        clone_dir: clone.clone_dir.clone(),
        question_closed: false,
        stale_price: false,
    };
    let policy = FileDropM5Policy {
        goal_id: Some("g1".into()),
        charter: Some(parse_and_validate_charter(charter).unwrap()),
        ..FileDropM5Policy::default()
    };
    let editable = ["solver/**".to_string(), "plan.toml".to_string()];
    let mut answers = FileDropProcessor::new(DefaultFileDropHooks::new())
        .with_m5_policy(policy)
        .process_outbox(&ctx, &git, &editable, &[], &mut ledger)
        .unwrap();
    answers.remove(0).answer
}

#[test]
fn a_plan_that_does_not_measure_a_limit_is_refused_at_check() {
    let answer = check_plan(CHARTER, "");
    assert_ne!(answer.reason.as_deref(), Some("plan_invalid"), "{answer:?}");

    let limited = format!("{CHARTER}\n[[limit]]\ntext = \"No item is lost.\"\n");
    let wire = "\n[[tripwire]]\nid = \"items\"\nstage = \"timed\"\nlimit = \"No item is lost.\"\nmax_loss = 0\n";
    let answer = check_plan(&limited, wire);
    assert_eq!(answer.reason.as_deref(), Some("plan_invalid"), "{answer:?}");
    let detail = answer.detail.unwrap_or_default();
    assert!(
        detail.contains("stage 'timed' is a metric; a limit needs a stage of type tripwire"),
        "{detail}"
    );
}
