//! Every screen of the window of `hx`, on made-up records: no account, no tool, no supervisor.
//!
//! `cargo run -p hx-tui --example alpha -- 80x24 [scene…]`
//!
//! Prints each scene as text. The tests draw the same scenes.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use hx_adapters::accounts::{Account, Closed, Limits, Model, Removal, Window, FIVE_HOURS, WEEK};
use hx_adapters::activity::Changed;
use hx_adapters::ProviderKind;
use hx_bench::images::Image;
use hx_bench::versions::{ChangedFile, Changes};
use hx_core::keeper::{Instrument, SessionEnd, SessionState, TaskState, GOAL};
use hx_core::{record_charter, reopen_charter, start_charter, Ledger};
use hx_tui::alpha::data::{papers, read_goal, View};
use hx_tui::alpha::{App, Do};
use hx_tui::Copied;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::{json, Value};
use tempfile::TempDir;

/// The home of a goal, written with the events that the loop writes.
pub struct Home {
    pub dir: TempDir,
    l: Ledger,
}

impl Home {
    pub fn new(goal: &str) -> Self {
        let mut home = Self::empty(goal);
        home.version("t0");
        home.starts(None);
        home
    }

    /// A goal that is still worked out, with its first words.
    pub fn draft(words: &str) -> Self {
        let mut home = Self::empty(words);
        home.message("n1", "owner", words, None);
        home
    }

    fn empty(goal: &str) -> Self {
        let dir = TempDir::new().expect("folder");
        let mut l = Ledger::open(dir.path()).expect("ledger");
        record_charter(&mut l, GOAL, goal).expect("charter");
        let file = json!({"project": "shop"});
        std::fs::write(dir.path().join("goal.json"), file.to_string()).expect("goal.json");
        Self { dir, l }
    }

    /// The owner starts it, with this as the goal.
    pub fn starts(&mut self, goal: Option<&str>) {
        start_charter(&mut self.l, GOAL, goal).expect("charter");
    }

    /// The owner opens it again: this was the goal, and these tasks were not over.
    pub fn opens(&mut self, goal: &str, tasks: &[&str]) {
        reopen_charter(&mut self.l, GOAL, goal).expect("charter");
        for id in tasks {
            let data = json!({"id": id, "state": "stopped", "text": "Begun.", "from": "t0",
                "why": "the owner stopped the work to change the goal"});
            self.add("task.changed", "runner", data);
        }
    }

    pub fn add(&mut self, event: &str, by: &str, data: Value) {
        let added = self.l.append(event, by, data);
        added.unwrap_or_else(|e| panic!("{event}: {e}"));
    }

    pub fn message(&mut self, id: &str, who: &str, text: &str, result: Option<&str>) {
        let by = if who == "owner" { "owner" } else { "runner" };
        let data = json!({"id": id, "who": who, "text": text, "result": result,
            "branch": result.map(|_| "hx/csv-export")});
        self.add("message.said", by, data);
    }

    /// Where the goal stands, in the words of the keeper.
    pub fn status(&mut self, text: &str) {
        self.add("status.said", "runner", json!({"text": text}));
    }

    pub fn task(&mut self, id: &str, state: &str, text: &str) {
        let data = json!({"id": id, "state": state, "text": text, "from": "t0"});
        self.add("task.changed", "runner", data);
    }

    pub fn version(&mut self, id: &str) {
        let task = id.split('.').next();
        let data = json!({"id": id, "task": task, "commit": "c", "left_out": []});
        self.add("version.kept", "runner", data);
    }

    /// A call of `bench`. Without `end` it runs.
    pub fn call(&mut self, id: &str, version: Option<&str>, end: Option<&str>, line: &str) {
        let line = Some(line).filter(|l| !l.is_empty());
        let data = json!({"id": id, "instrument": "bench", "set": "o1", "version": version,
            "args": "", "end": end, "line": line});
        self.add("call.changed", "runner", data);
    }

    /// A session at work: the keeper without a task, or a worker.
    pub fn session(&mut self, id: &str, task: Option<&str>, account: &str) {
        let role = if task.is_some() { "worker" } else { "keeper" };
        let data = json!({"id": id, "role": role, "task": task, "account": account,
            "tool_version": "1", "state": "started"});
        self.add("session.changed", "runner", data);
    }

    /// `more` is the end, and the time to wake at if there is one.
    pub fn session_ended(&mut self, id: &str, role: &str, account: &str, more: Value) {
        let mut data = json!({"id": id, "role": role, "account": account, "tool_version": "1",
            "state": "ended", "end": "ended"});
        for (field, value) in more.as_object().expect("fields") {
            data[field] = value.clone();
        }
        self.add("session.changed", "runner", data);
    }

    /// The raw stream that the tool of a session has written so far.
    pub fn stream(&self, session: &str, lines: &[Value]) {
        let file = self.dir.path().join("sessions").join(session);
        std::fs::create_dir_all(file.join("raw")).expect("folder");
        let lines: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(file.join("raw/stdout.jsonl"), lines).expect("stream");
    }

    pub fn instrument(&mut self, id: &str, name: &str, state: &str, text: &str) {
        let data = json!({"id": id, "name": name, "state": state, "text": text});
        self.add("instrument.set", "runner", data);
    }

    /// The files of an instrument in use.
    pub fn files(&self, id: &str, files: &[(&str, &str)]) {
        for (name, text) in files {
            let file = self.dir.path().join("instruments").join(id).join(name);
            std::fs::create_dir_all(file.parent().expect("folder")).expect("folder");
            std::fs::write(&file, text).expect("file");
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(file, mode).expect("mode");
        }
    }

    /// Puts an instrument in use that hx keeps running.
    pub fn service(&mut self, id: &str, name: &str) {
        self.files(id, &[("serve", "#!/bin/sh\n")]);
        self.instrument(id, name, "in_use", "Looks for what is new.");
    }

    /// Puts a page in use, at port 4711.
    pub fn page(&mut self, id: &str) {
        let file = json!({"project": "shop", "ports": {"page": 4711}});
        std::fs::write(self.dir.path().join("goal.json"), file.to_string()).expect("goal.json");
        self.files(id, &[("serve", "#!/bin/sh\n")]);
        self.instrument(id, "page", "in_use", "Shows the checks.");
    }

    /// What the window reads, with a supervisor that seems to run and one account.
    pub fn view(&self) -> View {
        let mut view = read_goal(self.dir.path()).expect("records");
        view.running = true;
        view.accounts = vec![account("claude-1", Some(0.61)), account("codex-1", None)];
        view
    }
}

/// `used` is the part of its 5 hours, and a third of that is the part of its week.
pub fn account(id: &str, used: Option<f64>) -> Account {
    let vendor = match id.split('-').next() {
        Some("claude") => ProviderKind::Claude,
        Some("codex") => ProviderKind::Codex,
        _ => ProviderKind::Agy,
    };
    let window = |used| Window {
        used,
        resets_at: None,
    };
    let both = |used: f64| {
        [(FIVE_HOURS, used), (WEEK, used / 3.0)].map(|(n, used)| (n.to_string(), window(used)))
    };
    let limits = Limits {
        windows: used.map(both).into_iter().flatten().collect(),
        used,
        ..Limits::default()
    };
    Account {
        id: id.to_string(),
        vendor,
        signed_in: true,
        signed_in_at: None,
        signed_out_at: None,
        already_here: false,
        selected: true,
        stop: false,
        removal: None,
        name: None,
        limits,
    }
}

/// Its 5 hours start again in two hours, and its week in three days.
pub fn with_times(mut a: Account) -> Account {
    let from_now = |minutes| Some(Utc::now() + TimeDelta::minutes(minutes));
    for (name, minutes) in [(FIVE_HOURS, 130), (WEEK, 3 * 24 * 60 + 5)] {
        if let Some(window) = a.limits.windows.get_mut(name) {
            window.resets_at = from_now(minutes);
        }
    }
    a
}

/// The used parts of its 5 hours and of its week, each with the minutes until it starts again.
pub fn used(id: &str, five: Option<(f64, i64)>, week: Option<(f64, i64)>) -> Account {
    let mut a = account(id, None);
    let limits = [(FIVE_HOURS, five), (WEEK, week)];
    for (name, (used, minutes)) in limits.into_iter().filter_map(|(n, l)| Some((n, l?))) {
        // Half a minute more: it is still that long when the scene is drawn.
        let resets_at = Some(Utc::now() + TimeDelta::seconds(minutes * 60 + 30));
        let window = Window { used, resets_at };
        a.limits.windows.insert(name.to_string(), window);
    }
    a
}

/// Eight accounts in every state between unused and used up. Five of them are a usual number.
pub fn eight() -> Vec<Account> {
    const DAY: i64 = 24 * 60;
    vec![
        used("claude-1", Some((0.61, 120)), Some((0.2, 3 * DAY))),
        no_five_hours(used("claude-2", None, Some((0.53, 5 * DAY)))),
        used("codex-1", Some((0.0, 300)), Some((0.09, 6 * DAY))),
        used("codex-2", Some((0.82, 45)), Some((0.76, 22 * 60))),
        used("agy-1", Some((1.0, 63)), Some((0.36, 7 * DAY))),
        used("claude-3", Some((0.44, 200)), Some((0.92, 35 * 60))),
        used("codex-3", Some((0.27, 245)), Some((0.68, 4 * DAY))),
        used("agy-2", Some((0.05, 292)), Some((0.12, 7 * DAY))),
    ]
}

/// Its plan has a week and no 5 hours.
pub fn no_five_hours(mut a: Account) -> Account {
    a.limits.no_five_hours = true;
    a
}

pub fn off(a: Account) -> Account {
    Account {
        selected: false,
        ..a
    }
}

pub fn named(mut a: Account, name: &str) -> Account {
    a.name = Some(name.to_string());
    a
}

/// So many of the eight, where the fourth one is off.
pub fn some_off(n: usize) -> (Vec<Account>, Vec<Account>) {
    let mut all = eight();
    all.truncate(n);
    let (off_ones, on) = all.into_iter().partition(|a| a.id == "codex-2");
    (on, Vec::into_iter(off_ones).map(off).collect())
}

/// As an hx from before noted it: one limit, and not which.
pub fn unnamed(mut a: Account) -> Account {
    a.limits.windows.clear();
    a
}

/// The sign-in that a tool had on this computer before hx, not turned on yet.
pub fn here(id: &str) -> Account {
    Account {
        already_here: true,
        selected: false,
        ..account(id, None)
    }
}

pub fn models() -> Vec<Model> {
    let model = |name: &str, shown: &str, efforts: &[&str]| Model {
        name: name.to_string(),
        shown: shown.to_string(),
        efforts: efforts.iter().map(|e| e.to_string()).collect(),
    };
    vec![
        model("big", "Big 5", &["low", "high", "max"]),
        model("small", "Small 5", &["low"]),
    ]
}

pub fn closed(mut a: Account, until: DateTime<Utc>) -> Account {
    let why = "limit reached".to_string();
    a.limits.closed = BTreeMap::from([(String::new(), Closed { until, why })]);
    a
}

/// The vendor bills what comes after the plan.
pub fn paid(mut a: Account) -> Account {
    a.limits.is_paid = true;
    a.limits.read_at = Some(Utc::now());
    a
}

/// One of those with 8 % left of its 5 hours.
pub fn stopped_early(id: &str) -> Account {
    paid(with_times(account(id, Some(0.92))))
}

/// The sessions have ended before their tasks were done.
pub fn cut_off(mut v: View) -> View {
    v.sessions.retain(|s| s.state == SessionState::Ended);
    let tasks = v.tasks.iter_mut();
    for task in tasks.filter(|t| t.state == TaskState::Running) {
        task.state = TaskState::Open;
    }
    v
}

pub fn app(view: View) -> App {
    let mut app = App::new(Utc::now());
    app.show_start(
        "In shop, from the last commit (a1b2c3d), so without app.py, notes.md, export/."
            .to_string(),
    );
    app.show(view);
    app.look();
    app
}

/// A tool of Claude at work: what it wants to do.
pub fn does(id: &str, tool: &str, input: Value) -> Value {
    let block = json!({"type": "tool_use", "id": id, "name": tool, "input": input});
    json!({"type": "assistant", "message": {"id": format!("m{id}"), "content": [block]}})
}

/// What came of it. `more` is what the tool knows beside the text.
pub fn did(id: &str, output: &str, is_error: bool, more: Value) -> Value {
    let block = json!({"type": "tool_result", "tool_use_id": id, "content": output,
        "is_error": is_error});
    json!({"type": "user", "message": {"content": [block]}, "tool_use_result": more})
}

pub fn says(id: &str, text: &str, new: u64, cached: u64) -> Value {
    json!({"type": "assistant", "message": {"id": id, "content": [{"type": "text", "text": text}],
        "usage": {"input_tokens": new, "output_tokens": 0, "cache_read_input_tokens": cached}}})
}

/// What a keeper did that is still at it: every kind of step.
/// Ctrl+O: the steps, then all that they printed, and then only the talk again.
pub fn more(a: &mut App) {
    let _ = a.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
}

fn steps() -> Vec<Value> {
    let patch = json!({"structuredPatch": [{"lines": [
        " def rows(orders):",
        "-    return [o.date for o in orders]",
        "+    for o in orders:",
        "+        yield o.date.isoformat(), o.price",
        " "
    ]}]});
    let tests = "test_button ok\ntest_file ok\ntest_dates ok\ntest_prices ok\n\n44 passed";
    let failed = "Traceback (most recent call last):\nKeyError: 'price'";
    vec![
        says("a", "I look at the export first.", 21_400, 180_000),
        does("1", "Read", json!({"file_path": "/srv/shop/app.py"})),
        did("1", "...", false, json!(null)),
        does("2", "Read", json!({"file_path": "/srv/shop/export/rows.py"})),
        did("2", "...", false, json!(null)),
        does("3", "Bash", json!({"command": "python export/rows.py --dry-run"})),
        did("3", failed, true, json!(null)),
        does("4", "Edit", json!({"file_path": "/srv/shop/export/rows.py"})),
        did("4", "", false, patch),
        does("5", "Bash", json!({"command": "python -m pytest checks"})),
        did("5", tests, false, json!(null)),
        says("b", "Every check passes. **Two things are left:**\n- the prices have no sign\n- `rows.py` reads each order twice", 3_100, 40_000),
        does("6", "Bash", json!({"command": "./ask task \"Read each order once.\""})),
    ]
}

pub fn press(app: &mut App, codes: &[KeyCode]) {
    for code in codes {
        let _ = app.key(KeyEvent::new(*code, KeyModifiers::NONE));
    }
}

/// Types this, which ends with a part of the name of a file, and the files come.
pub fn names(a: &mut App, typed: &str) {
    let files = [
        "README.md",
        "app/orders.py",
        "app/orders_page.html",
        "app/prices.py",
        "checks/orders/dates.txt",
        "checks/orders/prices.txt",
        "docs/how-people-order-and-what-they-see-of-it-on-the-page-of-their-account.md",
        "old/order.py",
        "notes.md",
    ];
    a.composer.insert(typed);
    assert!(a.wants_files());
    a.show_files(files.map(String::from).to_vec());
    // As the loop does before the next key.
    let mut term = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    term.draw(|f| a.draw(f)).expect("draw");
}

const DRAFT_FIRST: &str = "# Orders as a file

People can download their orders from the orders page.

## Done when
- a button on the orders page gives a file
- every order is in it once

## Still open
- which kind of file
- whose orders
";
const DRAFT: &str = "# Orders as a file

People can download their own orders from the orders page.

## Done when
- a button on the orders page gives a CSV file
- it opens in a spreadsheet, with prices as plain numbers
- every order is in it once, the newest first

## Not part of it
- the orders of other people

## Still open
- what somebody gets who has no orders yet
";
const DRAFT_MORE: &str = "
## How it is checked
- twenty orders with odd names, prices and dates, made for this
- the file is opened with the two spreadsheets that people use here
- the old page still prints as before, on paper and as PDF

## Later, not now
- a file for each month
- a mail with the file in it
- the same for invoices, once they have a page of their own
- a choice of what is in the file
";

const GOAL_WORDS: &str = "Let people download their orders as a CSV file";
const INSTRUMENT_WORDS: &str =
    "Counts the checks that pass: the button is on the orders page, the \
    file opens in a spreadsheet, and every order is in it once.\nIt cannot see whether the button \
    is easy to find.";

const STATUS_WORDS: &str =
    "The export works and holds every order. What is left are the dates, which \
    come out the wrong way round, and the empty list. Then I look at the old pages once more and \
    give it to you, this evening if nothing else breaks on the way.";

/// What a version changed: a file with another name, one that is no text, one that was changed and a
/// new one.
pub fn changes() -> Changes {
    let file = |name: &str, numbers, lines: &[&str]| ChangedFile {
        name: name.to_string(),
        was: None,
        numbers,
        lines: lines.iter().map(|l| changed(l)).collect(),
    };
    let talk = [
        " # The talk",
        " ",
        "-Good evening.",
        "-First the ropes.",
        "+The wind came at four.",
        " Then the storm.",
        "@",
        "-Thank you.",
        "+Now you know why I count the knots.",
    ];
    let moved = ChangedFile {
        was: Some("ropes.md".to_string()),
        ..file("left-out/ropes.md", Some((0, 0)), &[])
    };
    Changes {
        files: vec![
            moved,
            file("sea.jpg", None, &[]),
            file("talk.md", Some((2, 3)), &talk),
            file("times.md", Some((1, 0)), &["+storm: 9 minutes"]),
        ],
        count: 4,
        come: 3,
        gone: 3,
    }
}

fn changed(line: &str) -> Changed {
    let (sign, rest) = line.split_at(1);
    let rest = rest.to_string();
    match sign {
        "+" => Changed::In(rest),
        "-" => Changed::Out(rest),
        "@" => Changed::Gap,
        _ => Changed::Same(rest),
    }
}

fn at_work() -> Home {
    let mut h = Home::new(GOAL_WORDS);
    h.instrument("o1", "bench", "in_use", INSTRUMENT_WORDS);
    h.task("t1", "ended", "Add the export.");
    h.version("t1.1");
    h.call("c1", Some("t1.1"), Some("ended"), "41 of 44 checks pass");
    h.task(
        "t2",
        "running",
        "Write dates and prices the way the page shows them.\nMore.",
    );
    h.task(
        "t3",
        "running",
        "Give an empty list its own file, with the header row in it.",
    );
    h.task(
        "t4",
        "open",
        "Look at the old pages with the new button on them.",
    );
    h.session("w1", None, "claude-1");
    h.session_ended("w1", "keeper", "claude-1", json!({}));
    h.session("w2", Some("t2"), "claude-1");
    h.session("w3", Some("t3"), "codex-1");
    let edit = json!({"file_path": "/srv/shop/export/dates.py"});
    h.stream(
        "w2",
        &[
            says("a", "The page writes 26 Dec 2026.", 8_000, 0),
            does("1", "Edit", edit),
        ],
    );
    let run = json!({"type": "command_execution", "id": "i1", "status": "in_progress",
        "command": "/bin/zsh -lc 'python -m pytest checks/empty.py'"});
    h.stream("w3", &[json!({"type": "item.started", "item": run})]);
    let words = "The file works and holds every order. Dates still come out the wrong way round, \
        so that is what I am after now.";
    h.message("n1", "keeper", words, None);
    h
}

const GOAL_AGAIN: &str = "Let people download their orders as a CSV file

- the invoices too, as PDF
";

/// The owner changes the goal in the middle of the work.
fn again(all: &mut Vec<(&'static str, App)>, typed: impl Fn(View, &str) -> App) {
    let mut h = at_work();
    h.status("41 of 44 checks pass. The dates are next, then the empty list, by about 18:00.");
    h.page("o3");
    h.call("c2", Some("t1.1"), None, "");
    all.push(("goal-part", typed(h.view(), "/")));
    all.push(("goal-typed", typed(h.view(), "/goal")));
    all.push(("goal-words", typed(h.view(), "/goal The invoices too.")));
    let mut a = app(h.view());
    press(&mut a, &[KeyCode::BackTab]);
    let _ = a.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
    all.push(("goal-page", a));

    let mut a = app(h.view());
    h.opens(GOAL_WORDS, &["t2", "t3", "t4"]);
    h.session_ended(
        "w2",
        "worker",
        "claude-1",
        json!({"end": "stopped", "task": "t2"}),
    );
    h.session_ended(
        "w3",
        "worker",
        "codex-1",
        json!({"end": "stopped", "task": "t3"}),
    );
    let talk = |h: &Home, goal: &str, is_theirs: bool| {
        let mut view = h.view();
        (view.draft, view.is_owners_turn) = (Some(goal.to_string()), is_theirs);
        view
    };
    a.show(talk(&h, GOAL_WORDS, true));
    all.push(("goal-again", a));
    all.push(("goal-same", typed(talk(&h, GOAL_WORDS, true), "/start")));
    h.message("n2", "owner", "The invoices too, as PDF.", None);
    h.session("w5", None, "claude-1");
    all.push(("goal-thinking", app(talk(&h, GOAL_WORDS, false))));
    let words = "Then the goal has a second part. What was measured for the orders still counts. \
        `bench` knows nothing of invoices, so I would change it first. Is one file for each invoice \
        right?";
    h.message("n3", "keeper", words, None);
    all.push(("goal-changed", app(talk(&h, GOAL_AGAIN, true))));
    all.push(("goal-start", typed(talk(&h, GOAL_AGAIN, true), "/start")));
    h.session_ended(
        "w5",
        "keeper",
        "claude-1",
        json!({"end": "stopped", "seen": ["n2"]}),
    );
    h.starts(Some(GOAL_AGAIN));
    h.session("w6", None, "claude-1");
    all.push(("goal-goes-on", app(h.view())));
}

/// Every screen, each by the name of what it shows.
pub fn scenes() -> Vec<(&'static str, App)> {
    let mut all: Vec<(&'static str, App)> = Vec::new();
    let no_goal = |accounts| View {
        accounts,
        ..View::default()
    };
    let one = || vec![account("claude-1", Some(0.61))];
    let ago = |hours: i64, minutes: i64| Utc::now() - TimeDelta::minutes(hours * 60 + minutes);

    all.push(("accounts-none", app(no_goal(vec![]))));
    let mut out = account("codex-1", None);
    out.signed_in = false;
    let mut first = no_goal(vec![]);
    first.others = vec![here("claude-1"), here("codex-1")];
    let mut a = app(first.clone());
    a.show_looking(true);
    all.push(("accounts-looking", a));
    all.push(("accounts-first", app(first.clone())));
    let mut a = app(no_goal(vec![account("claude-1", Some(0.61)), out.clone()]));
    press(&mut a, &[KeyCode::Tab, KeyCode::Tab, KeyCode::Down]);
    all.push(("accounts", a));
    // What the tools said about them.
    let mut near = with_times(account("claude-2", Some(0.93)));
    near.selected = false;
    let mut view = no_goal(vec![
        with_times(account("claude-1", Some(0.5))),
        with_times(account("codex-1", Some(0.78))),
    ]);
    view.others = vec![near, here("agy-1")];
    let mut a = app(view);
    press(&mut a, &[KeyCode::Tab; 2]);
    let asked = a.to_ask();
    for (account, address) in asked.iter().zip(["me@home.example", "me@work.example"]) {
        a.show_address(&account.id, Some(address.to_string()));
    }
    all.push(("accounts-asked", a));
    for (name, keys) in [
        ("keeper", &[][..]),
        (
            "keeper-set",
            &[KeyCode::Right, KeyCode::Down, KeyCode::Right],
        ),
    ] {
        let mut a = app(no_goal(one()));
        press(&mut a, &[KeyCode::BackTab, KeyCode::Enter]);
        a.show_models(ProviderKind::Claude, Some(models()));
        press(&mut a, keys);
        all.push((name, a));
    }
    let mut a = app(first);
    press(&mut a, &[KeyCode::Tab, KeyCode::Down]);
    all.push(("menu", a));
    let typed = |view: View, words: &str| {
        let mut a = app(view);
        a.composer.insert(words);
        a
    };
    all.push(("start", app(no_goal(one()))));
    all.push(("start-typed", typed(no_goal(one()), GOAL_WORDS)));
    let mut a = app(no_goal(one()));
    names(&mut a, "Make @order");
    all.push(("start-names", a));
    all.push(("start-command", typed(no_goal(one()), "/st")));
    let words = format!("/start {GOAL_WORDS}");
    all.push(("start-at-once", typed(no_goal(one()), &words)));
    let mut view = no_goal(one());
    view.keeper = Some("codex".to_string());
    all.push(("start-out", typed(view, GOAL_WORDS)));

    // The talk before the work: nothing is there yet, then the goal takes shape.
    let mut h = Home::draft("People keep asking me for their orders as a file");
    h.session("w1", None, "claude-1");
    let files = ["app/orders.py", "app/orders_page.html", "README.md"];
    let read = |(n, file): (usize, &&str)| {
        let id = format!("r{n}");
        let input = json!({"file_path": format!("/srv/shop/{file}")});
        [
            does(&id, "Read", input),
            did(&id, "...", false, json!(null)),
        ]
    };
    let mut talked: Vec<Value> = files.iter().enumerate().flat_map(read).collect();
    h.stream("w1", &talked);
    all.push(("draft-new", app(h.view())));
    let words = "The orders page can only be printed today, so a button there that gives a file is \
        little work. Two things change what I would build:\n\n\
        1. Who opens the file? For a spreadsheet I would take **CSV**, with prices as plain numbers.\n\
        2. Is it one person's own orders, or also all of them for you?";
    h.message("n2", "keeper", words, None);
    let say = json!({"command": "./ask say \"The orders page can only be printed\""});
    let wait = json!({"command": "./ask wait owner"});
    talked.extend([
        does("s1", "Bash", say),
        did("s1", "said", false, json!(null)),
        does(
            "e1",
            "Write",
            json!({"file_path": "goal.md", "content": DRAFT_FIRST}),
        ),
        did("e1", "", false, json!(null)),
        does("s2", "Bash", wait),
    ]);
    h.stream("w1", &talked);
    let turn = |h: &Home, goal: &str| {
        let mut view = h.view();
        (view.draft, view.is_owners_turn) = (Some(goal.to_string()), true);
        view
    };
    all.push(("draft", app(turn(&h, DRAFT_FIRST))));
    // The owner answers, and the goal changes.
    let mut a = app(turn(&h, DRAFT_FIRST));
    h.message("n3", "owner", "A spreadsheet. Only their own orders.", None);
    let mut view = turn(&h, DRAFT_FIRST);
    view.is_owners_turn = false;
    a.show(view.clone());
    a.look();
    all.push(("draft-thinking", a));
    let mut a = app(turn(&h, DRAFT_FIRST));
    h.message(
        "n4",
        "keeper",
        "Then it is clear to me: a CSV of one's own orders, the newest first. What should somebody \
        see who has none yet? I would give them a file with only its header.",
        None,
    );
    let mut before = turn(&h, DRAFT_FIRST);
    before.messages.truncate(2);
    let mut b = app(before);
    b.show(view);
    b.show(turn(&h, DRAFT));
    b.look();
    all.push(("draft-turn", b));
    a.show(turn(&h, DRAFT));
    press(&mut a, &[KeyCode::Char('/')]);
    all.push(("draft-command", a));
    all.push(("draft-start", typed(turn(&h, DRAFT), "/start")));
    let long = format!("{DRAFT}{DRAFT_MORE}");
    all.push(("draft-long", app(turn(&h, &long))));
    let mut a = app(turn(&h, &long));
    let _ = a.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
    all.push(("draft-whole", a));
    let mut a = app(turn(&h, DRAFT));
    press(&mut a, &[KeyCode::BackTab]);
    all.push(("draft-settings", a));
    h.session_ended("w1", "keeper", "claude-1", json!({"end": "stopped"}));
    h.starts(Some(DRAFT));
    h.version("t0");
    h.session("w2", None, "claude-1");
    all.push(("started", app(h.view())));

    let mut h = Home::new("Show that every even number above two is a sum of two primes");
    h.session("w1", None, "claude-1");
    all.push(("talk-thinking", app(h.view())));
    let mut stopped = h.view();
    stopped.sessions[0].state = SessionState::Ended;
    stopped.sessions[0].end = Some(SessionEnd::Interrupted);
    stopped.sessions[0].ended_at = Some(Utc::now());
    all.push(("talk-interrupted", app(stopped)));
    let words = "Before I build anything: do you want the whole statement, or is every number up \
        to a bound enough for you? The whole one is open, so I would start with steps that a \
        checker can confirm one by one.";
    h.message("n1", "keeper", words, None);
    all.push(("talk", app(h.view())));
    let mut a = app(h.view());
    a.paste("The whole one. It starts from what I drew here: ");
    a.pasted(Ok(Copied::Image(Image {
        kind: "png".to_string(),
        bytes: Arc::default(),
    })));
    a.paste(", the lower half.");
    all.push(("image", a));
    let mut a = app(h.view());
    names(&mut a, "The bound is in @o");
    press(&mut a, &[KeyCode::Down]);
    all.push(("names", a));
    // The keeper that was picked cannot serve, and something is typed already.
    let mut view = h.view();
    view.sessions[0].state = SessionState::Ended;
    view.sessions[0].end = Some(SessionEnd::SignedOut);
    view.sessions[0].ended_at = Some(Utc::now());
    view.keeper = Some("codex/big-6".to_string());
    view.accounts[1].signed_in = false;
    let mut a = app(view);
    a.composer.insert("The whole one.");
    all.push(("keeper-out", a));

    // Where it stands, short and new, and as long and old as one can be.
    let mut h = at_work();
    h.status("41 of 44 checks pass. The dates are next, then the empty list, by about 18:00.");
    let mut view = h.view();
    view.status.as_mut().expect("a status").at = ago(0, 12);
    all.push(("status", app(view)));
    h.status(&STATUS_WORDS.chars().take(200).collect::<String>());
    h.service("o2", "queue");
    let mut view = h.view();
    view.status.as_mut().expect("a status").at = ago(26, 0);
    all.push(("status-long", app(view)));

    let mut h = at_work();
    all.push(("work", app(h.view())));
    let mut a = app(h.view());
    press(&mut a, &[KeyCode::Tab, KeyCode::Down]);
    all.push(("workers", a));
    let mut a = app(h.view());
    press(&mut a, &[KeyCode::BackTab, KeyCode::Down]);
    all.push(("settings", a));
    // The tools of the keeper and of a worker get no answer.
    let mut lost = at_work();
    let retry =
        json!({"type": "system", "subtype": "api_retry", "attempt": 54, "error": "unknown"});
    lost.session("w4", None, "claude-1");
    let begun = says("a", "I look at both.", 2_000, 0);
    lost.stream("w4", &[begun, retry.clone()]);
    lost.stream("w2", &[retry]);
    all.push(("retrying", app(lost.view())));
    let mut a = app(lost.view());
    press(&mut a, &[KeyCode::Tab]);
    all.push(("retrying-worker", a));
    let mut a = app(h.view());
    press(&mut a, &[KeyCode::Tab; 2]);
    press(&mut a, &[KeyCode::Char(' ')]);
    all.push(("leaving", a));
    // Every state that an account can be in, during work.
    let until = Utc::now() + TimeDelta::minutes(130);
    let mut view = h.view();
    let full = closed(with_times(account("claude-2", Some(1.0))), until);
    view.accounts = vec![
        with_times(account("claude-1", Some(0.61))),
        full,
        unnamed(account("codex-1", Some(0.78))),
        out.clone(),
    ];
    view.accounts[3].id = "codex-2".to_string();
    view.others = vec![off(account("agy-1", None)), here("agy-2")];
    let mut going = off(account("agy-3", None));
    (going.signed_in, going.removal) = (false, Some(Removal::Begun));
    view.others.push(going);
    let addresses = ["me@home.example", "me@work.example"].into_iter().cycle();
    let of = |view: &View, keys: &[KeyCode]| {
        let mut a = app(view.clone());
        press(&mut a, &[KeyCode::Tab; 2]);
        press(&mut a, keys);
        for (account, address) in a.to_ask().iter().zip(addresses.clone()) {
            a.show_address(&account.id, Some(address.to_string()));
        }
        a
    };
    for (name, down) in [
        ("accounts-odd", 0),
        ("accounts-full", 1),
        ("accounts-unnamed", 2),
        ("accounts-out", 3),
        ("accounts-off", 4),
        ("accounts-here", 5),
        ("accounts-going", 6),
        ("accounts-add", 7),
    ] {
        all.push((name, of(&view, &vec![KeyCode::Right; down])));
    }
    // One that a tool is being asked about, and where another one is added.
    let mut odd = view.clone();
    let mut out_on = account("claude-2", None);
    out_on.signed_in = false;
    odd.accounts = vec![unnamed(account("claude-1", Some(0.78))), out_on];
    odd.others = vec![off(account("codex-1", None)), here("agy-1")];
    let mut a = app(odd);
    press(&mut a, &[KeyCode::Tab; 2]);
    let asked = a.to_ask();
    let said = asked.iter().zip(addresses.clone());
    for (account, address) in said.filter(|(a, _)| a.id != "agy-1") {
        a.show_address(&account.id, Some(address.to_string()));
    }
    press(&mut a, &[KeyCode::Char('a')]);
    all.push(("accounts-adding", a));
    let mut a = app(view.clone());
    a.to_ask();
    all.push(("work-odd", a));
    view.others.clear();
    for (page, beside, n) in [
        ("accounts-one", "work-one", 1),
        ("accounts-many", "work-many", 5),
        ("accounts-eight", "work-eight", 8),
    ] {
        (view.accounts, view.others) = some_off(n);
        all.push((page, of(&view, &[])));
        all.push((beside, app(view.clone())));
    }
    (view.accounts, view.others) = some_off(5);
    let keys = [KeyCode::Right, KeyCode::Char('x')];
    all.push(("accounts-remove", of(&view, &keys)));
    all.push(("accounts-turn-off", of(&view, &[KeyCode::Char(' ')])));
    // The owner gave them names, two of them the same one and one as long as it can be.
    let names = ["work", "", "home", "work", "café du port"];
    for (account, name) in view.accounts.iter_mut().zip(names) {
        *account = named(account.clone(), name);
    }
    all.push(("accounts-named", of(&view, &[])));
    all.push(("accounts-naming", of(&view, &[KeyCode::Char('r')])));
    all.push(("work-named", app(view.clone())));
    again(&mut all, typed);
    h.session("w4", None, "claude-1");
    h.stream("w4", &steps());
    all.push(("folded", app(h.view())));
    let mut a = app(h.view());
    more(&mut a);
    all.push(("steps", a));
    let mut a = app(h.view());
    more(&mut a);
    more(&mut a);
    all.push(("steps-whole", a));
    h.session_ended("w4", "keeper", "claude-1", json!({}));
    // A night: the keeper asked, the owner answered, and it asked again before it went on.
    h.message(
        "n2",
        "owner",
        "The day first, and keep the old names.",
        None,
    );
    let words = "Two ways are possible for the prices: with the sign, as on the page, or as plain \
        numbers, which a spreadsheet can add up. Which do you want? Until you say, I take plain \
        numbers.";
    h.message("n3", "keeper", words, None);
    let mut view = h.view();
    let times = [ago(10, 0), ago(9, 20), ago(4, 10)];
    for (message, at) in view.messages.iter_mut().zip(times) {
        message.at = at;
    }
    view.instruments[0].at = ago(9, 50);
    let times = [
        ("w1", ago(10, 1), ago(9, 58)),
        ("w4", ago(9, 19), ago(4, 9)),
    ];
    for (id, from, to) in times {
        let session = view.sessions.iter_mut().find(|s| s.id == id);
        let session = session.expect("a session");
        (session.started_at, session.ended_at) = (from, Some(to));
    }
    all.push(("night", app(view.clone())));
    let mut a = app(view.clone());
    press(&mut a, &[KeyCode::Esc, KeyCode::Esc]);
    all.push(("back", a));
    let mut a = app(view.clone());
    let back = [KeyCode::Esc, KeyCode::Esc, KeyCode::Up, KeyCode::Enter];
    press(&mut a, &back);
    all.push(("back-sure", a));
    let mut a = app(view.clone());
    press(&mut a, &back);
    press(&mut a, &[KeyCode::Enter]);
    all.push(("reword", a));
    view.instruments[0].at = ago(4, 0);
    all.push(("question", app(view.clone())));
    // The keeper put several in use after its question.
    for (n, name) in (2..).zip(["queue", "page", "watch", "taste", "speed"]) {
        view.instruments.push(Instrument {
            id: format!("o{n}"),
            name: name.to_string(),
            at: ago(3, 60 - n),
            ..view.instruments[0].clone()
        });
    }
    let mut a = app(view);
    more(&mut a);
    all.push(("many", a));
    h.instrument("o2", "bench", "dropped", "It counted one list twice.");
    let mut a = app(h.view());
    more(&mut a);
    all.push(("dropped", a));
    h.page("o3");
    all.push(("page", app(h.view())));
    let mut view = h.view();
    let words = "Another program uses the address of the page, http://localhost:4711.";
    view.page_trouble = Some(words.to_string());
    all.push(("page-trouble", app(view)));
    h.instrument(
        "o4",
        "bench",
        "in_use",
        "Counts the checks that pass, the empty list once.",
    );
    all.push(("two", app(h.view())));
    // In the settings, after the keeper, the two ways to stop and the dashboard.
    let history = [
        KeyCode::BackTab,
        KeyCode::Down,
        KeyCode::Down,
        KeyCode::Down,
        KeyCode::Down,
        KeyCode::Enter,
    ];
    let mut a = app(h.view());
    press(&mut a, &history);
    all.push(("history", a));
    h.files("o1", &[("run", "#!/bin/sh\nfor c in checks/*; do\n")]);
    h.files("o4", &[("run", "#!/bin/sh\nfor c in checks/[a-z]*; do\n")]);
    let view = h.view();
    let words = papers(h.dir.path(), &view.instruments, "o4").expect("papers");
    let mut a = app(view);
    press(&mut a, &history);
    press(&mut a, &[KeyCode::Enter]);
    a.show_papers(words);
    all.push(("papers", a));
    h.service("o5", "queue");
    h.service("o6", "feed");
    all.push(("watching", app(h.view())));
    let mut view = h.view();
    view.services[1].trouble = Some("The queue failed, exit code 1. I start it again.".to_string());
    all.push(("watching-down", app(view)));
    let mut view = cut_off(h.view());
    (view.stopped, view.port) = (true, None);
    all.push(("stopped", app(view)));
    let mut view = h.view();
    view.is_finishing = true;
    all.push(("finishing", app(view.clone())));
    let mut a = app(view);
    press(&mut a, &[KeyCode::BackTab]);
    all.push(("finishing-settings", a));
    let mut view = cut_off(h.view());
    let until = Utc::now() + TimeDelta::hours(3);
    view.accounts = one().into_iter().map(|a| closed(a, until)).collect();
    all.push(("used-up", app(view)));
    let mut view = cut_off(h.view());
    view.accounts = vec![out];
    all.push(("signed-out", app(view)));
    let mut view = cut_off(h.view());
    view.accounts = vec![stopped_early("claude-1")];
    all.push(("paid", app(view)));
    // One is used inside its plan, the next one has come to the end of that, and of the third one
    // nobody knows how much is left.
    let mut view = h.view();
    view.accounts = vec![
        paid(with_times(account("claude-1", Some(0.61)))),
        stopped_early("claude-2"),
        paid(account("codex-1", None)),
        with_times(account("codex-2", Some(0.3))),
    ];
    all.push(("work-paid", app(view.clone())));
    for (name, right) in [
        ("accounts-paid", 0),
        ("accounts-stopped", 1),
        ("accounts-no-number", 2),
    ] {
        let mut a = app(view.clone());
        press(&mut a, &[KeyCode::Tab; 2]);
        press(&mut a, &vec![KeyCode::Right; right]);
        all.push((name, a));
    }
    let mut view = h.view();
    view.trouble = Some("Less than 1 GB is free. I go on when there is room.".to_string());
    all.push(("trouble", app(view)));

    let mut h = Home::new("Write the talk I give in May, twenty minutes, for people who sail");
    h.task("t1", "ended", "Write it.");
    h.version("t1.1");
    h.session("w1", None, "claude-1");
    let words = "This is the version I would give. The storm comes first now, and the part about \
        ropes is gone. Read it aloud once: I could not time it.";
    h.message("n1", "keeper", words, Some("t1.1"));
    h.session_ended("w1", "keeper", "claude-1", json!({}));
    all.push(("given", app(h.view())));
    // In the settings, after the keeper, Stop and the dashboard.
    let result = |read: Option<Changes>| {
        let mut a = app(h.view());
        press(&mut a, &[KeyCode::BackTab]);
        press(&mut a, &[KeyCode::Down; 3]);
        let act = a.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        if let (Some(Do::ReadChanges(of)), Some(read)) = (act, read) {
            a.show_changes(&of, Ok(read));
        }
        a
    };
    all.push(("result-opening", result(None)));
    all.push(("result", result(Some(changes()))));
    let large = Changes {
        count: 257,
        come: 9_310,
        ..changes()
    };
    all.push(("result-large", result(Some(large))));
    let mut a = app(h.view());
    let words = "I could not copy the project: the disk is full. Nothing was changed.";
    a.say(words.to_string(), false);
    all.push(("message", a));
    all
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let size = args.first().map_or("80x24", String::as_str);
    let (w, h) = size.split_once('x').expect("WxH");
    let (w, h): (u16, u16) = (w.parse().expect("W"), h.parse().expect("H"));
    for (name, mut app) in scenes() {
        if args.len() > 1 && !args[1..].iter().any(|a| a == name) {
            continue;
        }
        let mut term = Terminal::new(TestBackend::new(w, h)).expect("terminal");
        term.draw(|f| app.draw(f)).expect("draw");
        let buf = term.backend().buffer();
        println!("---- {name}");
        for y in 0..h {
            let row: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
            println!("{}", row.trim_end());
        }
    }
}
