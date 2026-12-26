//! `hx goal close` finds the result itself, and every page gives the same distance
//! (`09-owner-controls.md` §10.2, `11-goals-and-judges.md` §3 & §8).

use std::path::Path;
use std::process::{Command, Output};

use hx_core::{
    adopt_measurement_plan, parse_and_validate_charter, record_charter, sha256_hex,
    validate_measurement_plan, Ledger,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const CHARTER: &str = r#"
[goal]
statement = "Add the export"
[done]
text = "All six checks pass."
[budget]
money = 0
"#;

const PLAN: &str = r#"
[plan]
goal = "GOAL"
kind = "KIND"
summary = "Six checks."
[[metric]]
id = "METRIC"
rung = "outcome"
origin = "ORIGIN"
[[stage]]
id = "checks"
type = "metric"
part = "working"
cmd = "./run"
metric = "METRIC"
decides = true
needs = "none"
[decision]
smallest_gain = 1
planned_job_error = 0
slots_per_block = 6
done_rule = { metric = "METRIC", op = "OP", value = VALUE, origin = "ORIGIN", rung = "outcome" }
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

fn hx(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hx"))
        .arg("--home")
        .arg(home)
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn record_plan(l: &mut Ledger, goal: &str, plan_id: &str, rule: [&str; 4]) -> String {
    let [metric, op, value, origin] = rule;
    let kind = if origin == "observed" {
        "blocks"
    } else {
        "program"
    };
    let plan = PLAN
        .replace("GOAL", goal)
        .replace("KIND", kind)
        .replace("METRIC", metric)
        .replace("OP", op)
        .replace("VALUE", value)
        .replace("ORIGIN", origin);
    let blob = l.store_blob(plan.as_bytes()).unwrap();
    l.append(
        "plan.recorded",
        "runner",
        json!({"id": plan_id, "goal": goal, "kind": kind, "plan": blob, "valid": true}),
    )
    .unwrap();
    plan
}

/// A goal with an adopted plan and a locked judge.
fn goal(l: &mut Ledger, goal: &str, judge: &str, rule: [&str; 4]) {
    record_charter(l, goal, CHARTER, "owner").unwrap();
    let plan_id = judge.replace('k', "m");
    let plan = record_plan(l, goal, &plan_id, rule);
    let valid = validate_measurement_plan(&parse_and_validate_charter(CHARTER).unwrap(), &plan);
    adopt_measurement_plan(l, goal, &plan_id, judge, 1, &valid.unwrap(), "owner").unwrap();
    for (state, by) in [
        ("building", "runner"),
        ("tested", "bench"),
        ("locked", "owner"),
    ] {
        l.append(
            "judge.changed",
            by,
            json!({"id": judge, "goal": goal, "state": state, "version": 1, "lock_hash": sha256_hex(judge.as_bytes())}),
        )
        .unwrap();
    }
}

/// An accepted version of `goal`, with one trial.
fn version(l: &mut Ledger, n: u32, goal: &str, judge: &str, score: f64) {
    let (base, art, lock) = (
        sha256_hex(b"base"),
        sha256_hex(format!("v{n}").as_bytes()),
        sha256_hex(judge.as_bytes()),
    );
    let mut add = |kind: &str, by: &str, d: Value| {
        l.append(kind, by, d)
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
    };
    let built = |hash: &str, u: &str| json!({"hash": hash, "commit": format!("c{n}"), "use": u, "toolchain": "t", "flags": ""});
    add("artifact.built", "bench", built(&base, "base"));
    add(
        "base.changed",
        "bench",
        json!({"id": format!("b{n}"), "commit": format!("c{n}"), "artifact": base, "origin": "ours",
            "lineage": "main", "class": "private"}),
    );
    add("artifact.built", "bench", built(&art, "candidate"));
    add(
        "question.created",
        "owner",
        json!({"id": format!("q{n}"), "kind": "build", "statement": "work", "class": "private",
            "origin": "owner", "card_allowance": 3, "goal": goal}),
    );
    add(
        "series.opened",
        "bench",
        json!({"id": format!("s{n}"), "use": "candidate", "question": format!("q{n}"), "base": format!("b{n}"),
            "base_artifact": base, "artifact": art, "evaluator_id": "e", "protocol_version": 1, "judge_lock": lock}),
    );
    add(
        "job.created",
        "bench",
        json!({"id": format!("j{n}"), "series": format!("s{n}"), "state": "done", "priority": 3, "commit": format!("c{n}")}),
    );
    add(
        "trial.recorded",
        "bench",
        json!({"id": format!("t{n}"), "job": format!("j{n}"), "index": 1, "arm": "c", "role": "candidate",
            "artifact": art, "lead_in": false, "score": score, "counters": {}}),
    );
    add(
        "verdict.recorded",
        "bench",
        json!({"id": format!("v{n}"), "series": format!("s{n}"), "outcome": "accepted", "mean": 1.0, "se": 0.0,
            "jobs": [format!("j{n}")], "plan": {}, "protocol_version": 1, "judge_lock": lock, "origin": "measured"}),
    );
}

fn reading(l: &mut Ledger, id: &str, metric: &str, value: f64) {
    l.append(
        "observation.recorded",
        "watcher",
        json!({"id": id, "metric": metric, "value": value, "source": "import"}),
    )
    .unwrap();
}

fn log(home: &Path) -> String {
    std::fs::read_to_string(home.join("ledger/events.jsonl")).unwrap()
}

#[test]
fn close_finds_the_result() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    {
        let mut l = Ledger::open(home).unwrap();
        goal(&mut l, "g1", "k1", ["checks_passed", ">=", "6", "measured"]);
        version(&mut l, 1, "g1", "k1", 5.0);
        version(&mut l, 2, "g1", "k1", 6.0);
    }
    let out = hx(home, &["goal", "close", "g1", "--state", "done"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "closed goal g1 as done: checks_passed is 6 (v2)\n"
    );
    let last: Value = serde_json::from_str(log(home).lines().last().unwrap()).unwrap();
    assert_eq!(last["type"], "charter.changed");
    assert_eq!(last["data"]["evidence"]["record_id"], "v2");
    assert_eq!(last["data"]["evidence"]["value"], 6.0);
}

#[test]
fn close_refuses_what_is_not_there() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    {
        let mut l = Ledger::open(home).unwrap();
        goal(&mut l, "g1", "k1", ["checks_passed", ">=", "6", "measured"]);
        goal(&mut l, "g2", "k2", ["checks_passed", ">=", "6", "measured"]);
        record_charter(&mut l, "g3", CHARTER, "owner").unwrap();
        version(&mut l, 1, "g1", "k1", 6.0);
        version(&mut l, 2, "g2", "k2", 5.0);
    }
    let before = log(home);
    for (goal, typed, said) in [
        ("g1", vec!["--record", "c10"], "record c10 does not exist"),
        (
            "g1",
            vec!["--record", "v2"],
            "v2 belongs to goal g2, not to goal g1",
        ),
        (
            "g1",
            vec!["--value", "7", "--record", "v1"],
            "the ledger says 6 (v1), not 7",
        ),
        ("g2", vec!["--value", "6"], "the ledger says 5 (v2), not 6"),
        (
            "g2",
            vec![],
            "checks_passed is 5 (v2), and the rule asks for >= 6",
        ),
        ("g3", vec![], "goal g3 has no done rule yet"),
    ] {
        let mut args = vec!["goal", "close", goal, "--state", "done"];
        args.extend(typed);
        let out = hx(home, &args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            text(&out.stderr).contains(said),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    assert_eq!(log(home), before, "a refusal writes nothing");
}

#[test]
fn distance_is_the_same_everywhere() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    {
        let mut l = Ledger::open(home).unwrap();
        goal(&mut l, "g1", "k1", ["complaints", "<=", "10", "observed"]);
        goal(&mut l, "g2", "k2", ["subs", ">=", "500", "observed"]);
        goal(&mut l, "g3", "k3", ["checks_passed", ">=", "6", "measured"]);
        goal(&mut l, "g4", "k4", ["subs", ">=", "900", "observed"]);
        reading(&mut l, "o1", "complaints", 12.0);
        l.append(
            "observation.recorded",
            "watcher",
            json!({"id": "o2", "metric": "subs", "value": 420.0, "source": "import", "goal": "g2"}),
        )
        .unwrap();
        version(&mut l, 1, "g3", "k3", 4.0);
    }
    let status: Value =
        serde_json::from_slice(&hx(home, &["--json", "status"]).stdout).expect("status");
    let page = |goal: &str| {
        let goals = status["goals"].as_array().unwrap();
        let g = goals.iter().find(|g| g["goal_id"] == goal).unwrap();
        g["done_distance"].as_str().unwrap().to_string()
    };
    for (goal, missing, value, record) in [
        ("g1", 2.0, 12.0, "o1"),
        ("g2", 80.0, 420.0, "o2"),
        ("g3", 2.0, 4.0, "v1"),
    ] {
        assert_eq!(
            page(goal),
            format!("{missing:.4} (now {value:.4}, {record})")
        );
        let show: Value =
            serde_json::from_slice(&hx(home, &["--json", "goal", "show", goal]).stdout).unwrap();
        assert_eq!(show["distance_to_done"], missing, "{show}");
        assert_eq!(show["latest_outcome_value"], value);
        assert_eq!(show["outcome_record"], record);
        let shown = text(&hx(home, &["goal", "show", goal]).stdout);
        assert!(
            shown.contains(&format!("(distance {missing:.1}, {record})")),
            "{shown}"
        );
        let closed = hx(home, &["goal", "close", goal, "--state", "done"]);
        assert_eq!(closed.status.code(), Some(1));
        assert!(text(&closed.stderr).contains(&format!("is {value} ({record})")));
    }
    // The reading of g2 is not a reading of g4, though both read the same metric.
    let none = "no explained reading of subs is recorded yet";
    assert_eq!(page("g4"), format!("unmeasured ({none})"));
    let shown = text(&hx(home, &["goal", "show", "g4"]).stdout);
    assert!(shown.contains(none), "{shown}");
}

#[test]
fn morning_names_the_next_command() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let next = || {
        let out = hx(home, &["--json", "status"]);
        let status: Value = serde_json::from_slice(&out.stdout).unwrap();
        let needs = status["needs_decision"].as_array().unwrap().clone();
        let mine = needs.iter().find(|n| n["kind"] == "plan_awaits_owner");
        mine.unwrap()["action"].as_str().unwrap().to_string()
    };
    record_charter(&mut Ledger::open(home).unwrap(), "g1", CHARTER, "owner").unwrap();
    assert_eq!(next(), "hx judge plan g1 <plan.toml>");
    let rule = ["checks_passed", ">=", "6", "measured"];
    record_plan(&mut Ledger::open(home).unwrap(), "g1", "m1", rule);
    assert_eq!(next(), "hx judge adopt m1");
    // Two plans: the owner chooses.
    record_plan(&mut Ledger::open(home).unwrap(), "g1", "m2", rule);
    assert_eq!(next(), "hx judge adopt <m1|m2>");
}
