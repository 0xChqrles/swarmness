//! How far a goal is from done, when a program counts it.

use hx_core::{
    adopt_measurement_plan, parse_and_validate_charter, record_charter, sha256_hex,
    validate_measurement_plan, Ledger,
};
use hx_tui::app::App;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::json;
use tempfile::TempDir;

const CHARTER: &str = r#"
[goal]
statement = "Add CSV export"
class = "private"
[done]
text = "I can export any report as CSV, and nothing else changes."
[budget]
money = 0
"#;
const PLAN: &str = r#"
[plan]
goal = "g1"
kind = "program"
summary = "Six checks."
[[metric]]
id = "checks_passed"
rung = "outcome"
origin = "measured"
[[stage]]
id = "checks"
type = "metric"
part = "working"
cmd = "./run"
metric = "checks_passed"
decides = true
needs = "none"
[decision]
smallest_gain = 1
planned_job_error = 0
done_rule = { metric = "checks_passed", op = ">=", value = 6, origin = "measured", rung = "outcome" }
[[planted]]
id = "better"
made_by = "variants/better"
expect = "better"
[[planted]]
id = "worse"
made_by = "variants/worse"
expect = "worse"
[[exploit]]
id = "none"
mechanism = "none known"
guard = "none"
[[blind_spot]]
id = "readable"
text = "Whether the code is easy to read."
direction = "over"
[audit]
uses_max = 5
sources = ["owner"]
"#;

/// A locked judge of six checks, and one accepted version per score, as the bench writes them:
/// none becomes a base.
fn home(scores: &[(&str, &str, u32)]) -> TempDir {
    home_with(scores, PLAN, "unit = \"checks\"", 0)
}

/// The same with another plan or unit, and with the first `older` versions judged before this
/// judge was there.
fn home_with(scores: &[(&str, &str, u32)], plan: &str, unit: &str, older: usize) -> TempDir {
    let dir = TempDir::new().unwrap();
    let mut l = Ledger::open(dir.path()).unwrap();
    record_charter(&mut l, "g1", CHARTER, "owner").unwrap();
    let blob = l.store_blob(plan.as_bytes()).unwrap();
    let config = l
        .store_blob(format!("[pack]\nname = \"p\"\n{unit}\n").as_bytes())
        .unwrap();
    let valid = validate_measurement_plan(&parse_and_validate_charter(CHARTER).unwrap(), plan);
    let lock = sha256_hex(b"lock");
    let mut add = |kind: &str, by: &str, data| l.append(kind, by, data).unwrap();
    add(
        "plan.recorded",
        "runner",
        json!({"id": "m1", "goal": "g1", "kind": "program", "plan": blob, "valid": true}),
    );
    adopt_measurement_plan(&mut l, "g1", "m1", "k1", 1, &valid.unwrap(), "owner").unwrap();
    let mut add = |kind: &str, by: &str, data| l.append(kind, by, data).unwrap();
    for (state, by) in [
        ("building", "runner"),
        ("tested", "bench"),
        ("locked", "owner"),
    ] {
        add(
            "judge.changed",
            by,
            json!({"id": "k1", "goal": "g1", "state": state, "kind": "program",
            "version": 1, "lock_hash": lock, "audit_uses_max": 5}),
        );
    }
    add(
        "pack.loaded",
        "bench",
        json!({"pack_hash": "p", "protocol_version": 1, "judge_kind": "program",
        "judge_lock": lock, "config": config}),
    );
    let base = sha256_hex(b"base");
    add(
        "artifact.built",
        "bench",
        json!({"hash": base, "commit": "c0", "use": "base", "exact": true, "toolchain": "t", "flags": ""}),
    );
    add(
        "base.changed",
        "bench",
        json!({"id": "b0", "commit": "c0", "artifact": base, "origin": "ours",
        "lineage": "main", "pieces": [], "class": "private"}),
    );
    for (i, (n, goal, score)) in scores.iter().enumerate() {
        let lock = if i < older {
            sha256_hex(b"older")
        } else {
            lock.clone()
        };
        let id = |p: &str| format!("{p}{n}");
        let art = sha256_hex(n.as_bytes());
        add(
            "question.created",
            "owner",
            json!({"id": id("q"), "kind": "build", "statement": format!("Part {n}"),
            "class": "private", "origin": "owner", "unsteered": false, "card_allowance": 3, "goal": goal}),
        );
        add(
            "artifact.built",
            "bench",
            json!({"hash": art, "commit": id("c"), "use": "candidate", "exact": true, "toolchain": "t", "flags": ""}),
        );
        add(
            "series.opened",
            "bench",
            json!({"id": id("s"), "use": "candidate", "question": id("q"), "base": "b0",
            "base_artifact": base, "artifact": art, "evaluator_id": "e", "protocol_version": 1, "judge_lock": lock}),
        );
        add(
            "verdict.recorded",
            "bench",
            json!({"id": id("v"), "series": id("s"), "outcome": "accepted", "mean": 1.0, "se": 0.0,
            "jobs": ["j"], "plan": {}, "protocol_version": 1, "judge_lock": lock, "origin": "measured", "rung": "outcome"}),
        );
        add(
            "job.created",
            "bench",
            json!({"id": id("j"), "series": id("s"), "state": "done", "priority": 3, "commit": id("c")}),
        );
        add(
            "trial.recorded",
            "bench",
            json!({"id": id("t"), "job": id("j"), "index": 1, "arm": "c", "role": "candidate",
            "artifact": art, "lead_in": false, "score": score, "counters": {}}),
        );
    }
    dir
}

fn screen(dir: &TempDir, seen: Option<f64>, (w, h): (u16, u16)) -> String {
    let mut app = App::inline(dir.path().to_path_buf(), false);
    app.seen = seen;
    if let (Some(_), Some(g)) = (seen, app.snap.goal.as_mut()) {
        g.readings[0].0 = 0.0; // the first version was there before the owner left
    }
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| hx_tui::ui::render(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let row = |y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>();
    (0..h).map(row).collect::<Vec<_>>().join("\n")
}

#[test]
fn a_counted_goal_says_how_many_of_how_many() {
    let dir = home(&[("1", "g1", 1), ("2", "g1", 4)]);
    for size in [(160, 48), (80, 24), (60, 20)] {
        let said = screen(&dir, None, size);
        assert!(
            said.contains("Best version: 4 of the 6 checks you asked for."),
            "{said}"
        );
        assert!(!said.contains("No check sees this"), "{said}");
    }
    let said = screen(&dir, Some(1.0), (100, 24));
    assert!(
        said.contains("Best version: 4 of the 6 checks you asked for, 3 more since you left."),
        "{said}"
    );
}

#[test]
fn a_full_count_is_not_done_and_names_what_no_check_sees() {
    let dir = home(&[("1", "g1", 6)]);
    let said = screen(&dir, None, (100, 24));
    assert!(
        said.contains(
            "Best version: 6 of the 6 checks you asked for. Only you can say that it is done."
        ),
        "{said}"
    );
    assert!(
        said.contains("No check sees this: Whether the code is easy to read."),
        "{said}"
    );
}

#[test]
fn a_version_of_another_goal_is_not_counted() {
    let dir = home(&[("1", "g1", 2), ("2", "g2", 6)]);
    let said = screen(&dir, None, (100, 24));
    assert!(
        said.contains("Best version: 2 of the 6 checks you asked for."),
        "{said}"
    );
}

#[test]
fn a_later_and_lesser_version_does_not_lower_the_best() {
    let dir = home(&[("1", "g1", 5), ("2", "g1", 3)]);
    assert!(
        screen(&dir, None, (100, 24)).contains("Best version: 5 of the 6 checks you asked for.")
    );
}

#[test]
fn a_score_with_an_error_says_nothing_about_the_distance() {
    let dir = home(&[("1", "g1", 2)]);
    let mut l = Ledger::open(dir.path()).unwrap();
    let art = sha256_hex(b"noisy");
    for (kind, data) in [
        (
            "artifact.built",
            json!({"hash": art, "commit": "c9", "use": "candidate", "exact": true, "toolchain": "t", "flags": ""}),
        ),
        (
            "series.opened",
            json!({"id": "s9", "use": "candidate", "question": "q1", "base": "b0", "base_artifact": sha256_hex(b"base"),
            "artifact": art, "evaluator_id": "e", "protocol_version": 1, "judge_lock": sha256_hex(b"lock")}),
        ),
        (
            "verdict.recorded",
            json!({"id": "v9", "series": "s9", "outcome": "accepted", "mean": 4.0, "se": 0.2, "jobs": ["j9"], "plan": {},
            "protocol_version": 1, "judge_lock": sha256_hex(b"lock"), "origin": "measured", "rung": "outcome"}),
        ),
        (
            "job.created",
            json!({"id": "j9", "series": "s9", "state": "done", "priority": 3, "commit": "c9"}),
        ),
        (
            "trial.recorded",
            json!({"id": "t9", "job": "j9", "index": 1, "arm": "c", "role": "candidate", "artifact": art,
            "lead_in": false, "score": 6, "counters": {}}),
        ),
    ] {
        l.append(kind, "bench", data).unwrap();
    }
    drop(l);
    assert!(
        screen(&dir, None, (100, 24)).contains("Best version: 2 of the 6 checks you asked for.")
    );
}

#[test]
fn a_score_of_an_older_judge_is_not_counted() {
    let dir = home_with(
        &[("1", "g1", 5), ("2", "g1", 2)],
        PLAN,
        "unit = \"checks\"",
        1,
    );
    let said = screen(&dir, None, (100, 24));
    assert!(said.contains("Best version: 2 of the 6"), "{said}");
}

#[test]
fn what_cannot_be_counted_upwards_in_a_unit_says_no_distance() {
    let fewer = PLAN.replace("op = \">=\", value = 6", "op = \"<=\", value = 2");
    for (plan, unit) in [(fewer.as_str(), "unit = \"warnings\""), (PLAN, "")] {
        let dir = home_with(&[("1", "g1", 5), ("2", "g1", 3)], plan, unit, 0);
        let said = screen(&dir, None, (100, 24));
        for never in ["Best version", "to go", "you asked for", "━"] {
            assert!(!said.contains(never), "{never}\n{said}");
        }
    }
}
