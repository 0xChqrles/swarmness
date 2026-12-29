//! The records of a goal with a keeper and workers (`docs/spec/records.md`).

use hx_core::keeper::*;
use hx_core::Ledger;
use serde_json::{json, Value};
use tempfile::TempDir;

struct Home {
    dir: TempDir,
    l: Ledger,
}

impl Home {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        Self {
            l: Ledger::open(dir.path()).unwrap(),
            dir,
        }
    }

    fn add(&mut self, event: &str, by: &str, data: Value) {
        self.l
            .append(event, by, data)
            .unwrap_or_else(|e| panic!("{event}: {e}"));
    }

    fn all(&self) -> impl PartialEq + std::fmt::Debug {
        let l = &self.l;
        (
            messages(l).unwrap(),
            tasks(l).unwrap(),
            versions(l).unwrap(),
            sessions(l).unwrap(),
            instruments(l).unwrap(),
            calls(l).unwrap(),
            wakes(l).unwrap(),
            status(l).unwrap(),
        )
    }
}

fn with(mut base: Value, more: Value) -> Value {
    for (k, v) in more.as_object().unwrap() {
        base[k] = v.clone();
    }
    base
}

fn message(more: Value) -> Value {
    with(json!({"id": "n1", "who": "keeper", "text": "hello"}), more)
}

fn task(more: Value) -> Value {
    let base = json!({"id": "t1", "state": "open", "text": "Write it.", "from": "t0"});
    with(base, more)
}

fn version(more: Value) -> Value {
    let base = json!({"id": "t1.1", "task": "t1", "from": "t0", "commit": "c1", "left_out": []});
    with(base, more)
}

fn session(more: Value) -> Value {
    let base = json!({"id": "w1", "role": "worker", "task": "t1", "account": "claude-1",
        "tool_version": "1.2.3", "state": "started"});
    with(base, more)
}

fn instrument(more: Value) -> Value {
    let base = json!({"id": "o1", "name": "bench", "state": "in_use", "text": "Counts the checks that pass."});
    with(base, more)
}

fn call(more: Value) -> Value {
    let base = json!({"id": "c1", "instrument": "bench", "set": "o1", "args": ""});
    with(base, more)
}

fn wake(more: Value) -> Value {
    let base = json!({"id": "k1", "instrument": "queue", "text": "A slot is free."});
    with(base, more)
}

#[test]
fn each_event_is_accepted_from_its_writer_only() {
    let cases = [
        ("message.said", "owner", message(json!({"who": "owner"}))),
        (
            "message.said",
            "runner",
            message(json!({"result": "t1.1", "branch": "hx/x"})),
        ),
        (
            "message.said",
            "runner",
            message(json!({"result": "t0", "folder": "/x/shop-x"})),
        ),
        ("task.changed", "runner", task(json!({}))),
        (
            "task.changed",
            "runner",
            task(
                json!({"state": "ended", "model": "claude/x", "no_instrument": true, "said": "s".repeat(4096), "why": null}),
            ),
        ),
        ("version.kept", "runner", version(json!({}))),
        (
            "version.kept",
            "runner",
            version(json!({"id": "t0", "task": "t0", "from": null})),
        ),
        (
            "version.kept",
            "runner",
            version(json!({"left_out": ["a"]})),
        ),
        ("session.changed", "runner", session(json!({}))),
        (
            "session.changed",
            "runner",
            session(
                json!({"role": "keeper", "task": null, "state": "ended", "end": "signed_out",
                "words": "no", "wake_at": "2027-01-10T21:14:03Z"}),
            ),
        ),
        ("instrument.set", "runner", instrument(json!({}))),
        (
            "instrument.set",
            "runner",
            instrument(json!({"state": "dropped", "text": "It was wrong."})),
        ),
        ("call.changed", "runner", call(json!({}))),
        (
            "call.changed",
            "runner",
            call(
                json!({"task": "t1", "version": "t0", "args": "é".repeat(200),
                "line": "6", "end": "ended"}),
            ),
        ),
        ("keeper.woken", "runner", wake(json!({}))),
        ("keeper.woken", "runner", wake(json!({"call": "c12"}))),
        ("status.said", "runner", json!({"text": "é".repeat(200)})),
        ("status.said", "runner", json!({"text": ""})),
    ];
    for (event, writer, data) in cases {
        for by in [
            "owner",
            "runner",
            "bench",
            "supervisor",
            "watcher",
            "release",
        ] {
            let mut h = Home::new();
            let got = h.l.append(event, by, data.clone());
            assert_eq!(got.is_ok(), by == writer, "{event} by {by}: {data} {got:?}");
        }
    }
}

#[test]
fn a_field_that_is_missing_or_wrong_is_refused() {
    let whole = [
        ("message.said", message(json!({})), "id who text"),
        ("task.changed", task(json!({})), "id state text from"),
        (
            "version.kept",
            version(json!({})),
            "id task commit left_out",
        ),
        (
            "session.changed",
            session(json!({})),
            "id role account tool_version state",
        ),
        (
            "instrument.set",
            instrument(json!({})),
            "id name state text",
        ),
        ("call.changed", call(json!({})), "id instrument set args"),
        ("keeper.woken", wake(json!({})), "id instrument text"),
        ("status.said", json!({"text": "Half is done."}), "text"),
    ];
    let mut cases = Vec::new();
    for (event, data, required) in whole {
        for field in required.split(' ') {
            let mut less = data.clone();
            less.as_object_mut().unwrap().remove(field);
            cases.push((event, less));
        }
        // The ledger stamps the times.
        cases.push((event, with(data, json!({"at": "2027-01-10T21:14:03Z"}))));
    }
    for (event, make, wrong) in [
        (
            "message.said",
            message as fn(Value) -> Value,
            vec![
                json!({"id": "t1"}),
                json!({"id": "n01"}),
                json!({"id": "n1.1"}),
                json!({"who": "worker"}),
                json!({"result": "t3"}),
                json!({"result": "../t3.1"}),
            ],
        ),
        (
            "task.changed",
            task,
            vec![
                json!({"id": "t1.1"}),
                json!({"id": "t"}),
                json!({"state": "done"}),
                json!({"from": "t1"}),
                json!({"from": "t1.0"}),
                json!({"said": "s".repeat(4097)}),
            ],
        ),
        (
            "version.kept",
            version,
            vec![
                json!({"id": "t1"}),
                json!({"id": "t2.1"}),
                json!({"from": "c1"}),
                json!({"left_out": "a"}),
            ],
        ),
        (
            "session.changed",
            session,
            vec![
                json!({"id": "l1"}),
                json!({"task": "t1.1"}),
                json!({"role": "judge"}),
                json!({"state": "ended", "end": "finished"}),
                json!({"wake_at": "tomorrow"}),
                json!({"started_at": "2027-01-10T21:14:03Z"}),
                json!({"ended_at": "2027-01-10T21:14:03Z"}),
            ],
        ),
        (
            "instrument.set",
            instrument,
            vec![
                json!({"id": "k1"}),
                json!({"state": "locked"}),
                json!({"text": 6}),
                json!({"name": ""}),
                json!({"name": "a/b"}),
                json!({"name": ".."}),
                json!({"name": "--drop"}),
                json!({"name": "o3"}),
            ],
        ),
        (
            "call.changed",
            call,
            vec![
                json!({"id": "k1"}),
                json!({"instrument": "../bench"}),
                json!({"set": "bench"}),
                json!({"task": "t1.1"}),
                json!({"version": "t1"}),
                json!({"args": "a".repeat(201)}),
                json!({"line": "a".repeat(201)}),
                json!({"started_at": "2027-01-10T21:14:03Z"}),
                json!({"ended_at": "2027-01-10T21:14:03Z"}),
            ],
        ),
        (
            "keeper.woken",
            wake,
            vec![
                json!({"id": "c1"}),
                json!({"instrument": "a b"}),
                json!({"call": "w1"}),
                json!({"text": "a".repeat(201)}),
            ],
        ),
    ] {
        cases.extend(wrong.into_iter().map(|w| (event, make(w))));
    }
    for text in [json!("a".repeat(201)), json!(6)] {
        cases.push(("status.said", json!({"text": text})));
    }
    let mut h = Home::new();
    for (event, data) in cases {
        let got = h.l.append(event, "runner", data.clone());
        assert!(got.is_err(), "{event}: {data}");
    }
    assert!(h.l.all_events().unwrap().is_empty());
    assert!(validate_keeper_event("leg.started", "runner", &json!({})).is_err());
}

#[test]
fn a_row_is_its_events_laid_over_each_other() {
    let mut h = Home::new();
    h.add("task.changed", "runner", task(json!({"model": "codex"})));
    h.add(
        "task.changed",
        "runner",
        task(json!({"state": "ended", "said": "It works.", "why": "x"})),
    );
    let t = tasks(&h.l).unwrap().remove(0);
    assert_eq!(
        (t.state, t.model.as_deref()),
        (TaskState::Ended, Some("codex"))
    );
    assert_eq!(t.said.as_deref(), Some("It works."));

    // A whole record may be written back: its times are the ledger's, and `None` clears a field.
    let again = Task {
        state: TaskState::Open,
        why: None,
        ..t.clone()
    };
    let data = serde_json::to_value(&again).unwrap();
    h.add("task.changed", "runner", data);
    let now = tasks(&h.l).unwrap().remove(0);
    let last = h.l.all_events().unwrap().pop().unwrap();
    assert_eq!(
        now.at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        last.ts
    );
    assert_eq!(
        now,
        Task {
            at: now.at,
            ..again
        }
    );

    h.add("session.changed", "runner", session(json!({"model": "x"})));
    let s = sessions(&h.l).unwrap().remove(0);
    assert_eq!((s.state, s.ended_at), (SessionState::Started, None));
    std::thread::sleep(std::time::Duration::from_millis(3));
    h.add(
        "session.changed",
        "runner",
        session(json!({"state": "ended", "end": "limit"})),
    );
    let ended = sessions(&h.l).unwrap().remove(0);
    assert_eq!((ended.end, ended.model), (Some(SessionEnd::Limit), s.model));
    assert_eq!(ended.started_at, s.started_at);
    assert!(ended.ended_at.unwrap() > s.started_at);
}

#[test]
fn the_start_is_a_version_and_no_task() {
    let mut h = Home::new();
    h.add(
        "version.kept",
        "runner",
        version(json!({"id": "t0", "task": "t0", "from": null})),
    );
    assert_eq!(tasks(&h.l).unwrap(), []);
    assert_eq!(versions(&h.l).unwrap()[0].from, None);
    assert_eq!(next_id(&h.l, "t").unwrap(), "t1");
}

#[test]
fn a_session_that_lives_can_be_recorded_again() {
    let mut h = Home::new();
    h.add("session.changed", "runner", session(json!({})));
    let before = sessions(&h.l).unwrap().remove(0);
    std::thread::sleep(std::time::Duration::from_millis(3));
    let named = session(json!({"next_keeper": "claude-2/x"}));
    h.add("session.changed", "runner", named);
    let now = sessions(&h.l).unwrap().remove(0);
    assert_eq!(now.next_keeper.as_deref(), Some("claude-2/x"));
    assert_eq!(now.started_at, before.started_at);
    assert_eq!((now.state, now.ended_at), (SessionState::Started, None));
}

#[test]
fn a_call_has_its_times_and_one_line_for_its_result() {
    let mut h = Home::new();
    h.add("call.changed", "runner", call(json!({"version": "t1.2"})));
    let runs = calls(&h.l).unwrap().remove(0);
    assert_eq!((runs.ended_at, runs.is_news()), (None, false));
    assert_eq!(
        (runs.what(), runs.result()),
        ("bench of t1.2".into(), "is running".into())
    );
    std::thread::sleep(std::time::Duration::from_millis(3));
    let mut end = |end: &str, line: Option<&str>| {
        let more = json!({"end": end, "line": line});
        h.add("call.changed", "runner", call(more));
        calls(&h.l).unwrap().remove(0)
    };
    let ended = end(ENDED, Some("6 of 7"));
    assert_eq!(ended.started_at, runs.started_at);
    assert!(ended.ended_at.unwrap() > runs.started_at);
    assert_eq!(ended.version, runs.version);
    for (how, line, result, is_news) in [
        (ENDED, Some("6 of 7"), "6 of 7", true),
        (ENDED, None, "it printed nothing", true),
        (
            "failed, exit code 3",
            Some("no key"),
            "failed, exit code 3: no key",
            true,
        ),
        (
            "cut off: hx was stopped",
            None,
            "cut off: hx was stopped",
            true,
        ),
        ("stopped: too slow", None, "stopped: too slow", false),
    ] {
        let c = end(how, line);
        assert_eq!((c.result().as_str(), c.is_news()), (result, is_news));
    }
}

#[test]
fn one_line_is_the_last_one_with_words_and_it_is_cut() {
    assert_eq!(one_line("first\n  6 of 7 \n\n").as_deref(), Some("6 of 7"));
    assert_eq!(one_line(&"é".repeat(5000)), Some("é".repeat(200)));
    assert_eq!(one_line(" \n\n"), None);
}

#[test]
fn ids_count_on_and_lists_follow_the_number() {
    let mut h = Home::new();
    for (prefix, first) in [
        ("t", "t1"),
        ("n", "n1"),
        ("w", "w1"),
        ("o", "o1"),
        ("c", "c1"),
        ("k", "k1"),
    ] {
        assert_eq!(next_id(&h.l, prefix).unwrap(), first);
    }
    assert!(next_id(&h.l, "s").is_err());

    for n in [2, 10, 9] {
        h.add(
            "message.said",
            "runner",
            message(json!({"id": format!("n{n}")})),
        );
        h.add(
            "task.changed",
            "runner",
            task(json!({"id": format!("t{n}")})),
        );
    }
    for n in [10, 9] {
        h.add(
            "version.kept",
            "runner",
            version(json!({"id": format!("t2.{n}"), "task": "t2"})),
        );
    }
    assert_eq!(next_id(&h.l, "n").unwrap(), "n11");
    assert_eq!(next_id(&h.l, "t").unwrap(), "t11");
    let of = |ids: Vec<String>| ids.join(" ");
    assert_eq!(
        of(messages(&h.l).unwrap().into_iter().map(|m| m.id).collect()),
        "n2 n9 n10"
    );
    assert_eq!(
        of(tasks(&h.l).unwrap().into_iter().map(|t| t.id).collect()),
        "t2 t9 t10"
    );
    assert_eq!(
        of(versions(&h.l).unwrap().into_iter().map(|v| v.id).collect()),
        "t2.9 t2.10"
    );
}

#[test]
fn the_newest_set_of_a_name_says_what_is_in_use() {
    let mut h = Home::new();
    let in_use = |h: &Home| -> Vec<String> {
        let sets = instruments_in_use(&h.l).unwrap();
        sets.into_iter().map(|o| o.id).collect()
    };
    assert!(in_use(&h).is_empty());
    for (id, name, state) in [
        ("o1", "queue", "in_use"),
        ("o2", "bench", "in_use"),
        ("o3", "bench", "in_use"),
        ("o4", "watch", "in_use"),
        ("o5", "watch", "dropped"),
    ] {
        let set = json!({"id": id, "name": name, "state": state});
        h.add("instrument.set", "runner", instrument(set));
    }
    assert_eq!(in_use(&h), ["o3", "o1"], "in the order of their names");
    assert_eq!(instruments(&h.l).unwrap().len(), 5, "all are history");
}

#[test]
fn a_ledger_built_again_from_its_events_gives_the_same_records() {
    let mut h = Home::new();
    h.add("message.said", "owner", message(json!({"who": "owner"})));
    h.add(
        "message.said",
        "runner",
        message(json!({"id": "n2", "result": "t1.1"})),
    );
    h.add("task.changed", "runner", task(json!({"model": "agy"})));
    h.add("session.changed", "runner", session(json!({})));
    h.add(
        "session.changed",
        "runner",
        session(json!({"state": "ended", "end": "ended"})),
    );
    h.add(
        "task.changed",
        "runner",
        task(json!({"state": "ended", "said": "Done."})),
    );
    h.add("version.kept", "runner", version(json!({})));
    h.add("instrument.set", "runner", instrument(json!({})));
    h.add("call.changed", "runner", call(json!({})));
    h.add("call.changed", "runner", call(json!({"end": "ended"})));
    h.add("keeper.woken", "runner", wake(json!({})));
    h.add("status.said", "runner", json!({"text": "Half is done."}));
    let all = h.all();

    let view = h.l.view_path().to_path_buf();
    drop(h.l);
    std::fs::remove_file(view).unwrap();
    h.l = Ledger::open(h.dir.path()).unwrap();
    assert_eq!(h.all(), all);
    h.l.rebuild().unwrap();
    assert_eq!(h.all(), all);
}

/// Going back is one message in place of another: nothing is deleted, and it can be done again.
#[test]
fn the_talk_goes_on_from_where_the_owner_went_back() {
    let mut h = Home::new();
    let mut at = Vec::new();
    for (n, who, text, instead_of) in [
        (1, "owner", "one", None),
        (2, "keeper", "two", None),
        (3, "owner", "three", None),
        (4, "keeper", "four", None),
        (5, "owner", "five", Some("n3")),
        (6, "keeper", "six", None),
        (7, "owner", "seven", Some("n5")),
    ] {
        let by = if who == "owner" { "owner" } else { "runner" };
        let more =
            json!({"id": format!("n{n}"), "who": who, "text": text, "instead_of": instead_of});
        h.add("message.said", by, message(more));
        at.push(messages(&h.l).unwrap().pop().unwrap().at);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let said = |h: &Home| -> Vec<String> {
        let all = messages(&h.l).unwrap().into_iter();
        all.map(|m| m.text).collect()
    };
    assert_eq!(said(&h), ["one", "two", "seven"]);
    assert_eq!(next_id(&h.l, "n").unwrap(), "n8");
    // The earliest point, for one who has heard neither, and the last for one who heard the first.
    let start = chrono::DateTime::UNIX_EPOCH;
    let to = |at, is_reworded| Some(WentBack { at, is_reworded });
    assert_eq!(went_back(&h.l, start).unwrap(), to(at[2], false));
    assert_eq!(went_back(&h.l, at[4]).unwrap(), to(at[4], true));
    assert_eq!(went_back(&h.l, at[6]).unwrap(), None);

    let goal = json!({"id": "n8", "who": "owner", "text": "Another.", "instead_of": GOAL});
    h.add("message.said", "owner", message(goal));
    assert_eq!(said(&h), [""; 0]);
    assert_eq!(went_back(&h.l, at[6]).unwrap(), to(start, false));

    // The keeper cannot, and it is always a message or the goal.
    for (by, more) in [
        ("runner", json!({"id": "n9", "instead_of": "n1"})),
        (
            "owner",
            json!({"id": "n9", "who": "owner", "instead_of": "t1"}),
        ),
        (
            "owner",
            json!({"id": "n9", "who": "owner", "instead_of": "n1.2"}),
        ),
    ] {
        assert!(h.l.append("message.said", by, message(more)).is_err());
    }
}

/// Only the last one counts, whatever the owner takes back of the talk, and an empty one is none.
#[test]
fn the_last_status_says_where_the_goal_stands() {
    let mut h = Home::new();
    let text = |h: &Home| status(&h.l).unwrap().map(|s| s.text);
    assert_eq!(text(&h), None, "a goal from before has none");
    h.add("message.said", "owner", message(json!({"who": "owner"})));
    for words in ["Half is done.", "Most is done."] {
        h.add("status.said", "runner", json!({"text": words}));
    }
    let instead = json!({"id": "n2", "who": "owner", "instead_of": "n1"});
    h.add("message.said", "owner", message(instead));
    assert_eq!(text(&h).as_deref(), Some("Most is done."));
    let said = &h.l.all_events().unwrap()[2].ts;
    let at = status(&h.l).unwrap().unwrap().at;
    assert_eq!(at, said.parse::<chrono::DateTime<chrono::Utc>>().unwrap());
    assert_eq!(messages(&h.l).unwrap().len(), 1, "it is no message");
    h.add("status.said", "runner", json!({"text": ""}));
    assert_eq!(text(&h), None);
}

/// A session of an hx from before 2026-12-27: no effort was given, and nothing is known of its model.
#[test]
fn a_session_on_an_old_record_can_be_read() {
    let mut h = Home::new();
    h.l.append("session.changed", "runner", session(json!({})))
        .unwrap();
    let old = sessions(&h.l).unwrap().remove(0);
    assert_eq!((&old.effort, old.asked_effort()), (&None, None));
    assert_eq!((old.answered, old.in_place_of), (None, None));

    let more =
        json!({"effort": "high", "is_usual_effort": true, "answered": "b-1", "in_place_of": "a-1"});
    h.l.append("session.changed", "runner", session(more))
        .unwrap();
    let new = sessions(&h.l).unwrap().remove(0);
    assert_eq!(
        (new.effort.as_deref(), new.asked_effort()),
        (Some("high"), None)
    );
    assert_eq!(new.answered.as_deref(), Some("b-1"));
    assert_eq!(new.in_place_of.as_deref(), Some("a-1"));
}
