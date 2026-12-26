//! The records of a goal with a keeper and workers (`docs/spec/02-data-model.md` §14).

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
            page_online(l).unwrap(),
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
    let base = json!({"id": "t1.1", "task": "t1", "from": "t0", "commit": "c1",
        "left_out": [], "measures": []});
    with(base, more)
}

fn session(more: Value) -> Value {
    let base = json!({"id": "w1", "role": "worker", "task": "t1", "account": "claude-1",
        "tool_version": "1.2.3", "state": "started"});
    with(base, more)
}

fn instrument(more: Value) -> Value {
    let base = json!({"id": "o1", "state": "in_use", "text": "Counts the checks that pass."});
    with(base, more)
}

fn page(more: Value) -> Value {
    with(json!({"id": "p1", "state": "online"}), more)
}

#[test]
fn each_event_is_accepted_from_its_writer_only() {
    let measured = json!([{"instrument": "o1", "result": "It reads well.", "end": "measured",
        "at": "2027-01-10T21:14:03.120Z"},
        {"instrument": "o2", "result": "not yet", "asked_at": "2027-01-10T21:14:03Z"},
        {"instrument": "o2"}]);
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
            version(json!({"left_out": ["a"], "measures": measured})),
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
        ("page.set", "runner", page(json!({}))),
        ("page.set", "runner", page(json!({"state": "dropped"}))),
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
            "id task commit left_out measures",
        ),
        (
            "session.changed",
            session(json!({})),
            "id role account tool_version state",
        ),
        ("instrument.set", instrument(json!({})), "id state text"),
        ("page.set", page(json!({})), "id state"),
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
                json!({"measures": [{"instrument": "k1"}]}),
                json!({"measures": [{"result": "5"}]}),
                json!({"measures": [{"instrument": "o1", "result": 5}]}),
                json!({"measures": [{"instrument": "o1", "result": "5".repeat(4097)}]}),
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
            ],
        ),
        (
            "page.set",
            page,
            vec![json!({"id": "o1"}), json!({"state": "up"})],
        ),
    ] {
        cases.extend(wrong.into_iter().map(|w| (event, make(w))));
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
        now.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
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
fn a_long_line_of_a_result_is_cut() {
    let line = |end: Option<&str>| {
        let result = Some(format!("first\n{}\n", "é".repeat(5000)));
        let (instrument, end) = ("o1".to_string(), end.map(String::from));
        let measure = Measure {
            instrument,
            result,
            end,
            asked_at: Some(chrono::Utc::now()),
            at: None,
        };
        measure.line()
    };
    assert_eq!(line(Some(MEASURED)), "é".repeat(200));
    assert_eq!(line(None), format!("not yet: {}", "é".repeat(200)));
}

#[test]
fn ids_count_from_these_records_only_and_lists_follow_the_number() {
    let mut h = Home::new();
    for (prefix, first) in [
        ("t", "t1"),
        ("n", "n1"),
        ("w", "w1"),
        ("o", "o1"),
        ("p", "p1"),
    ] {
        assert_eq!(next_id(&h.l, prefix).unwrap(), first);
    }
    assert!(next_id(&h.l, "s").is_err());

    // Another record with the same letter moves the ledger's own counter, not this one.
    h.add(
        "observation.recorded",
        "watcher",
        json!({"id": "o40", "metric": "m", "value": 1, "source": "import"}),
    );
    assert_eq!(h.l.next_id("o").unwrap(), "o41");
    assert_eq!(next_id(&h.l, "o").unwrap(), "o1");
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
fn the_last_entry_says_what_is_in_use() {
    let mut h = Home::new();
    assert_eq!(instrument_in_use(&h.l).unwrap(), None);
    assert_eq!(page_online(&h.l).unwrap(), None);
    let set = |h: &mut Home, id: &str, state: &str| {
        h.add(
            "instrument.set",
            "runner",
            instrument(json!({"id": id, "state": state})),
        );
    };
    set(&mut h, "o1", "in_use");
    set(&mut h, "o2", "in_use");
    assert_eq!(instrument_in_use(&h.l).unwrap().unwrap().id, "o2");
    set(&mut h, "o3", "dropped");
    assert_eq!(instrument_in_use(&h.l).unwrap(), None);
    assert_eq!(instruments(&h.l).unwrap().len(), 3, "all are history");

    h.add("page.set", "runner", page(json!({})));
    assert_eq!(page_online(&h.l).unwrap().unwrap().id, "p1");
    h.add(
        "page.set",
        "runner",
        page(json!({"id": "p2", "state": "dropped"})),
    );
    assert_eq!(page_online(&h.l).unwrap(), None);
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
    h.add(
        "version.kept",
        "runner",
        version(json!({"measures": [{"instrument": "o1", "result": "6", "end": "measured"}]})),
    );
    h.add("instrument.set", "runner", instrument(json!({})));
    h.add("page.set", "runner", page(json!({})));
    let all = h.all();

    let view = h.l.view_path().to_path_buf();
    drop(h.l);
    std::fs::remove_file(view).unwrap();
    h.l = Ledger::open(h.dir.path()).unwrap();
    assert_eq!(h.all(), all);
    h.l.rebuild().unwrap();
    assert_eq!(h.all(), all);
}
