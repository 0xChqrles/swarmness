//! Which goal a question, a series and a verdict belong to (`11-goals-and-judges.md` §3,
//! `02-data-model.md` §12.4).

use hx_core::{
    build_hard_ledger_header, close_charter, done_standing, goal_for_new_question, goal_for_series,
    goal_for_work, has_goals, open_goals, record_charter, CharterState, Ledger, WorkGoal,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const LOCK: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const CHARTER: &str = r#"
[goal]
statement = "Make the toy score higher."

[done]
text = "The toy score is 10 or more."

[budget]
quota_share = { claude = 0.5 }
owner_minutes_per_week = 30
money = 0
"#;

fn ask(ledger: &mut Ledger, id: &str, goal: Option<&str>) {
    let mut q = json!({
        "id": id, "kind": "build", "statement": format!("work {id}"), "class": "private",
        "origin": "owner", "card_allowance": 3, "state": "open", "sources": [],
    });
    if let Some(g) = goal {
        q["goal"] = json!(g);
    }
    ledger.append("question.created", "owner", q).unwrap();
}

fn one(goal: &str) -> WorkGoal {
    WorkGoal::One(goal.to_string())
}

/// The stamps of the ledger have milliseconds: keeps "before" apart from "at the same time".
fn next_instant() {
    std::thread::sleep(std::time::Duration::from_millis(5));
}

#[test]
fn goal_for_work_names_the_goal() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();

    // No goal in the ledger.
    ask(&mut ledger, "q1", None);
    assert!(!has_goals(&ledger).unwrap());
    assert_eq!(open_goals(&ledger).unwrap(), Vec::<String>::new());
    assert_eq!(goal_for_work(&ledger, None).unwrap(), WorkGoal::None);
    assert_eq!(goal_for_work(&ledger, Some("q1")).unwrap(), WorkGoal::None);

    // One goal, a draft: it is open. A question filed before it does not get it.
    next_instant();
    record_charter(&mut ledger, "g1", CHARTER, "owner").unwrap();
    ask(&mut ledger, "q2", None);
    ask(&mut ledger, "q3", Some("g1"));
    assert!(has_goals(&ledger).unwrap());
    assert_eq!(open_goals(&ledger).unwrap(), ["g1"]);
    assert_eq!(goal_for_work(&ledger, None).unwrap(), one("g1"));
    assert_eq!(goal_for_work(&ledger, Some("q1")).unwrap(), WorkGoal::None);
    assert_eq!(goal_for_work(&ledger, Some("q2")).unwrap(), one("g1"));
    assert_eq!(goal_for_work(&ledger, Some("q3")).unwrap(), one("g1"));
    // An unknown question belongs to nothing, even with one goal open.
    assert_eq!(goal_for_work(&ledger, Some("q99")).unwrap(), WorkGoal::None);
    assert_eq!(goal_for_work(&ledger, Some("")).unwrap(), WorkGoal::None);

    // Two goals: a question without a goal no longer gets one.
    record_charter(&mut ledger, "g2", CHARTER, "owner").unwrap();
    ask(&mut ledger, "q4", None);
    ask(&mut ledger, "q5", Some("g2"));
    assert_eq!(open_goals(&ledger).unwrap(), ["g1", "g2"]);
    assert_eq!(
        goal_for_work(&ledger, None).unwrap(),
        WorkGoal::Several(vec!["g1".to_string(), "g2".to_string()])
    );
    for q in ["q1", "q2", "q4"] {
        assert_eq!(goal_for_work(&ledger, Some(q)).unwrap(), WorkGoal::None);
    }
    assert_eq!(goal_for_work(&ledger, Some("q5")).unwrap(), one("g2"));

    // A closed goal is not open, but it stays the goal of its own questions, and it still counts:
    // a question without a goal does not slide to the goal that is left.
    close_charter(
        &mut ledger,
        "g1",
        CharterState::Stopped,
        None,
        None,
        "owner",
    )
    .unwrap();
    assert_eq!(open_goals(&ledger).unwrap(), ["g2"]);
    assert_eq!(goal_for_work(&ledger, None).unwrap(), one("g2"));
    assert_eq!(goal_for_work(&ledger, Some("q3")).unwrap(), one("g1"));
    assert_eq!(goal_for_work(&ledger, Some("q4")).unwrap(), WorkGoal::None);
}

#[test]
fn a_new_question_takes_its_parents_goal_else_the_only_open_one() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    ask(&mut ledger, "q1", None);
    assert_eq!(goal_for_new_question(&ledger, None).unwrap(), None);
    assert_eq!(goal_for_new_question(&ledger, Some("q1")).unwrap(), None);

    next_instant();
    record_charter(&mut ledger, "g1", CHARTER, "owner").unwrap();
    let g1 = Some("g1".to_string());
    assert_eq!(goal_for_new_question(&ledger, None).unwrap(), g1);
    assert_eq!(goal_for_new_question(&ledger, Some("q1")).unwrap(), g1);

    record_charter(&mut ledger, "g2", CHARTER, "owner").unwrap();
    ask(&mut ledger, "q2", Some("g2"));
    assert_eq!(goal_for_new_question(&ledger, None).unwrap(), None);
    assert_eq!(goal_for_new_question(&ledger, Some("q1")).unwrap(), None);
    assert_eq!(
        goal_for_new_question(&ledger, Some("q2")).unwrap(),
        Some("g2".to_string())
    );
}

/// Two goals, each with a judge of the same lock hash: two judges made from one pack.
fn two_goals_one_lock(ledger: &mut Ledger) {
    ledger
        .append(
            "artifact.built",
            "bench",
            json!({"hash": "a1", "commit": "c1", "use": "base", "toolchain": "toy", "flags": ""}),
        )
        .unwrap();
    base(ledger, "b1", None);
    for (goal, judge) in [("g1", "k1"), ("g2", "k2")] {
        record_charter(ledger, goal, CHARTER, "owner").unwrap();
        ledger
            .append(
                "judge.changed",
                "owner",
                json!({"id": judge, "goal": goal, "version": 1, "kind": "program",
                       "state": "locked", "lock_hash": LOCK}),
            )
            .unwrap();
    }
}

fn base(ledger: &mut Ledger, id: &str, verdict: Option<&str>) {
    ledger
        .append(
            "base.changed",
            "bench",
            json!({"id": id, "commit": "c1", "artifact": "a1", "origin": "ours",
                   "lineage": "main", "class": "private", "verdict": verdict}),
        )
        .unwrap();
}

fn series(id: &str, goal: Option<Value>) -> Value {
    let mut s = json!({
        "id": id, "use": "candidate", "base": "b1", "base_artifact": "a1", "artifact": "a1",
        "evaluator_id": "e1", "protocol_version": 1, "judge_lock": LOCK,
    });
    if let Some(g) = goal {
        s["goal"] = g;
    }
    s
}

fn verdict(id: &str, series: &str, goal: Option<Value>) -> Value {
    let mut v = json!({
        "id": id, "series": series, "outcome": "accepted", "mean": 1.0, "se": 0.1, "jobs": [],
        "plan": {}, "protocol_version": 1, "judge_lock": LOCK, "origin": "measured",
    });
    if let Some(g) = goal {
        v["goal"] = g;
    }
    v
}

/// The last base that the header of `goal` counts as this goal's own.
fn base_of(ledger: &Ledger, goal: &str) -> Option<String> {
    build_hard_ledger_header(ledger, goal)
        .unwrap()
        .confirmed_base
}

#[test]
fn a_verdict_belongs_to_the_goal_it_names_not_to_a_shared_lock() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    two_goals_one_lock(&mut ledger);

    // An old event names no goal, and its lock fits two goals: it belongs to neither.
    ledger
        .append("series.opened", "bench", series("s1", None))
        .unwrap();
    ledger
        .append("verdict.recorded", "bench", verdict("v1", "s1", None))
        .unwrap();
    base(&mut ledger, "b2", Some("v1"));
    assert_eq!(goal_for_series(ledger.connection(), "s1").unwrap(), None);
    assert_eq!(base_of(&ledger, "g1"), None);
    assert_eq!(base_of(&ledger, "g2"), None);

    // The series names the goal; its verdict may leave it out.
    ledger
        .append("series.opened", "bench", series("s2", Some(json!("g2"))))
        .unwrap();
    ledger
        .append("verdict.recorded", "bench", verdict("v2", "s2", None))
        .unwrap();
    base(&mut ledger, "b3", Some("v2"));
    // Only the verdict names it: the series was opened before the field existed.
    ledger
        .append("series.opened", "bench", series("s3", None))
        .unwrap();
    ledger
        .append(
            "verdict.recorded",
            "bench",
            verdict("v3", "s3", Some(json!("g1"))),
        )
        .unwrap();
    base(&mut ledger, "b4", Some("v3"));

    let check = |ledger: &Ledger| {
        assert_eq!(
            goal_for_series(ledger.connection(), "s2").unwrap(),
            Some("g2".to_string())
        );
        assert_eq!(base_of(ledger, "g1").as_deref(), Some("b4"));
        assert_eq!(base_of(ledger, "g2").as_deref(), Some("b3"));
    };
    check(&ledger);
    let before = ledger.export_all_tables_canonical().unwrap();
    ledger.rebuild().unwrap();
    check(&ledger);
    assert_eq!(ledger.export_all_tables_canonical().unwrap(), before);
    check(&Ledger::open_read_only(dir.path()).unwrap());
}

#[test]
fn a_question_still_gives_its_goal_to_its_series() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    two_goals_one_lock(&mut ledger);
    ask(&mut ledger, "q1", Some("g1"));
    let mut s = series("s1", None);
    s["question"] = json!("q1");
    ledger.append("series.opened", "bench", s).unwrap();
    ledger
        .append("verdict.recorded", "bench", verdict("v1", "s1", None))
        .unwrap();
    base(&mut ledger, "b2", Some("v1"));
    assert_eq!(
        goal_for_series(ledger.connection(), "s1").unwrap(),
        Some("g1".to_string())
    );
    assert_eq!(goal_for_series(ledger.connection(), "s9").unwrap(), None);
    assert_eq!(base_of(&ledger, "g1").as_deref(), Some("b2"));
    assert_eq!(base_of(&ledger, "g2"), None);
}

#[test]
fn a_wrong_goal_on_a_series_or_verdict_is_refused() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    two_goals_one_lock(&mut ledger);
    ledger
        .append("series.opened", "bench", series("s1", Some(json!("g1"))))
        .unwrap();
    let events = ledger.all_events().unwrap().len();
    let mut refused = |kind: &str, data: Value, why: &str| {
        let err = ledger.append(kind, "bench", data).unwrap_err().to_string();
        assert!(err.contains(why), "{err}");
    };
    for bad in [json!("g9"), json!(""), json!(3)] {
        refused("series.opened", series("s2", Some(bad.clone())), "goal");
        refused("verdict.recorded", verdict("v1", "s1", Some(bad)), "goal");
    }
    refused(
        "verdict.recorded",
        verdict("v1", "s1", Some(json!("g2"))),
        "series 's1' is for goal 'g1'",
    );
    assert_eq!(ledger.all_events().unwrap().len(), events);
}

#[test]
fn a_view_made_before_the_field_is_kept() {
    let dir = TempDir::new().unwrap();
    let before = {
        let mut ledger = Ledger::open(dir.path()).unwrap();
        two_goals_one_lock(&mut ledger);
        ledger
            .append("series.opened", "bench", series("s1", None))
            .unwrap();
        ledger
            .append("verdict.recorded", "bench", verdict("v1", "s1", None))
            .unwrap();
        ledger.export_all_tables_canonical().unwrap()
    };
    // Events without the field leave nothing of it in the view.
    assert!(!before.contains("series_goal:") && !before.contains("verdict_goal:"));
    // A reader that cannot rebuild still reads it, and a writer does not rebuild it.
    let reader = Ledger::open_read_only(dir.path()).unwrap();
    assert_eq!(goal_for_series(reader.connection(), "s1").unwrap(), None);
    drop(reader);
    let again = Ledger::open(dir.path()).unwrap();
    assert_eq!(again.export_all_tables_canonical().unwrap(), before);
}

#[test]
fn a_goal_without_a_done_rule_has_no_standing() {
    let dir = TempDir::new().unwrap();
    let mut ledger = Ledger::open(dir.path()).unwrap();
    record_charter(&mut ledger, "g1", CHARTER, "owner").unwrap();
    assert!(done_standing(&ledger, "g1").unwrap().is_none());
}
