//! The window of `hx`: which screen is shown, what it says, what Enter agrees to, and that
//! looking writes nothing. The records are made up by the example, so both draw the same scenes.

#[allow(dead_code)]
#[path = "../examples/alpha.rs"]
mod example;

use std::collections::BTreeMap;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use chrono::{Local, TimeDelta, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use example::{
    account, app, closed, cut_off, did, does, here, models, more, paid, press, says, scenes, Home,
};
use hx_adapters::accounts::{Account, Window, FAILED_LAST, FIVE_HOURS, WEEK};
use hx_adapters::ProviderKind;
use hx_bench::ask::clock;
use hx_tui::alpha::data::{papers, read_goal, start_line, View};
use hx_tui::alpha::screens::{screen_of, sentence, Screen};
use hx_tui::alpha::{App, Do};
use hx_tui::is_clean;
use hx_tui::theme::{heat_ink, LIFT};
use ratatui::backend::TestBackend;
use ratatui::style::Modifier;
use ratatui::Terminal;
use serde_json::json;

const SIZES: [(u16, u16); 12] = [
    (200, 60),
    (160, 48),
    (160, 44),
    (140, 42),
    (120, 40),
    (120, 36),
    (110, 32),
    (100, 30),
    (80, 24),
    (60, 20),
    (40, 12),
    (20, 5),
];

fn rows(app: &mut App, (w, h): (u16, u16)) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    assert!(buf.content.iter().all(|c| is_clean(c.symbol())));
    let row = |y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>();
    (0..h).map(row).collect()
}

/// The words on the screen, whatever the lines they are broken into. Where a line stands between two
/// columns, all of the left one comes first.
fn words(app: &mut App) -> String {
    let all = rows(app, (80, 24));
    let halves = all.iter().map(|r| r.split_once(" │ ").unwrap_or((r, "")));
    let (left, right): (Vec<&str>, Vec<&str>) = halves.unzip();
    let words = left.iter().chain(&right).flat_map(|r| r.split_whitespace());
    words.collect::<Vec<_>>().join(" ")
}

/// Draws, waits until what is offered counts, and presses Enter.
fn enter(app: &mut App) -> Option<Do> {
    words(app);
    app.now += TimeDelta::seconds(1);
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
}

fn esc(app: &mut App) -> Option<Do> {
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
}

/// The rows of the open panel, without the words of the screen behind it.
fn panel_rows(app: &mut App) -> Vec<String> {
    let menu = rows(app, (80, 24));
    let place = |r: &String| r.find("Go back").map(|at| r[..at].chars().count());
    let left = menu.iter().find_map(place).unwrap();
    let inside = |r: String| r.chars().skip(left).take(34).collect::<String>();
    let rows = menu.into_iter().map(inside);
    let rows = rows.skip_while(|r| !r.starts_with("Go back"));
    let rows = rows.map(|r| r.trim_end().to_string());
    rows.take_while(|r| !r.is_empty()).collect()
}

/// What stands in the columns of a panel that also says something.
fn in_front(app: &mut App) -> String {
    let all = rows(app, (80, 24));
    let place = |r: &String| r.find("Go back").map(|at| r[..at].chars().count());
    let left = all.iter().find_map(place).unwrap();
    let inside = |r: String| r.chars().skip(left).take(32).collect::<String>();
    let all: Vec<String> = all.into_iter().map(inside).collect();
    let words = all.iter().flat_map(|r| r.split_whitespace());
    words.collect::<Vec<_>>().join(" ")
}

/// Presses and releases the mouse on these words.
fn click(app: &mut App, words: &str) -> Option<Do> {
    click_after(app, words, 0)
}

/// The same, so many cells after the first of them.
fn click_after(app: &mut App, words: &str, cells: usize) -> Option<Do> {
    let all = rows(app, (80, 24));
    let place = |(y, r): (usize, &String)| Some((y, r[..r.find(words)?].chars().count()));
    let (y, x) = all.iter().enumerate().find_map(place).unwrap();
    let mut mouse = |kind| {
        app.mouse(MouseEvent {
            kind,
            column: (x + cells) as u16,
            row: y as u16,
            modifiers: KeyModifiers::NONE,
        })
    };
    let done = mouse(MouseEventKind::Down(MouseButton::Left));
    done.or(mouse(MouseEventKind::Up(MouseButton::Left)))
}

/// Chooses a row of the panel, or once there is a goal a part of the window or a setting.
fn choose(app: &mut App, item: &str) -> Option<Do> {
    let menu = if !words(app).starts_with("Chat ") {
        press(app, &[KeyCode::Tab]);
        panel_rows(app)
    } else {
        if ["Accounts", "Instruments"].contains(&item) {
            return click(app, item);
        }
        click(app, "Settings");
        settings(app)
    };
    let at = menu.iter().position(|r| r.starts_with(item));
    let at = at.unwrap_or_else(|| panic!("no {item} in {menu:#?}"));
    press(app, &vec![KeyCode::Down; at]);
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
}

/// The rows of the settings.
fn settings(app: &mut App) -> Vec<String> {
    let all = rows(app, (80, 24))
        .into_iter()
        .map(|r| r.trim().to_string());
    let rows = all.skip_while(|r| !r.starts_with("Keeper "));
    rows.take_while(|r| !r.is_empty()).collect()
}

fn no_goal(ids: &[&str]) -> View {
    View {
        accounts: ids.iter().map(|id| account(id, None)).collect(),
        ..View::default()
    }
}

/// A goal whose keeper has thought once and has nothing more to do.
fn at_rest() -> Home {
    let mut h = Home::new("Do it");
    h.session("w1", None, "claude-1");
    h.session_ended("w1", "keeper", "claude-1", json!({}));
    h
}

#[test]
fn one_screen_for_each_state() {
    assert_eq!(screen_of(&View::default()), Screen::Accounts);
    let mut out = no_goal(&["claude-1"]);
    out.accounts[0].signed_in = false;
    assert_eq!(screen_of(&out), Screen::Accounts, "none is connected");
    assert_eq!(screen_of(&no_goal(&["claude-1"])), Screen::Goal);

    let mut h = at_rest();
    assert_eq!(screen_of(&h.view()), Screen::Talk, "no task yet");
    let mut signed_out = h.view();
    signed_out
        .accounts
        .iter_mut()
        .for_each(|a| a.signed_in = false);
    assert_eq!(screen_of(&signed_out), Screen::Talk, "the goal stays");
    h.instrument("o1", "bench", "in_use", "Counts.");
    assert_eq!(screen_of(&h.view()), Screen::Talk, "until the first task");

    let mut h = at_rest();
    h.task("t1", "open", "Begin.");
    assert_eq!(screen_of(&h.view()), Screen::Work);
}

/// One case for each row of the table in `docs/spec/window.md`, in its order:
/// each view also has what the later rows ask for.
#[test]
fn the_first_row_that_applies_is_said() {
    let now = Utc::now();
    let mut h = Home::new("Do it");
    h.task("t1", "running", "Begin.");
    h.call("c1", None, None, "");
    h.message("n1", "keeper", "I would take this one.", Some("t1.1"));
    h.session("w1", Some("t1"), "claude-1");
    let mut v = h.view();
    v.accounts = vec![account("claude-1", None), paid(account("codex-1", None))];
    v.accounts[0].signed_in = false;
    v.trouble = Some("Less than 1 GB is free. I go on when there is room.".to_string());
    v.stopped = true;

    assert_eq!(sentence(&v, now), "Stopped. Enter goes on.");
    v.stopped = false;
    let trouble = "Less than 1 GB is free. I go on when there is room.";
    assert_eq!(sentence(&v, now), trouble);
    v.trouble = None;
    // Who is at work goes on, although no account could start one more.
    assert_eq!(sentence(&v, now), "1 worker is on it.");
    let mut v = cut_off(v);
    assert_eq!(sentence(&v, now), "Claude 1 is signed out. Enter signs in.");
    let out = v.accounts.remove(0);
    let is_paid = "Paid extra usage is on for ChatGPT 1. Switch it off in its settings; I check \
        again.";
    assert_eq!(sentence(&v, now), is_paid);

    let until = now + TimeDelta::minutes(30);
    let later = now + TimeDelta::hours(50);
    v.accounts = vec![
        closed(account("claude-1", None), later),
        closed(account("codex-1", None), until),
    ];
    let same_day = until.with_timezone(&Local).date_naive() == Local::now().date_naive();
    let shape = if same_day { "%H:%M" } else { "%-d %b %H:%M" };
    let at = until.with_timezone(&Local).format(shape);
    let used_up = format!("Every account is used up until {at}. I go on then.");
    assert_eq!(sentence(&v, now), used_up);
    let day = later.with_timezone(&Local).format("%-d %b %H:%M");
    v.accounts.pop();
    assert!(sentence(&v, now).contains(&format!("until {day}.")));

    // While one account is open the work goes on, whatever is wrong with the others.
    v.calls.clear();
    v.accounts = vec![out, paid(account("codex-1", None)), account("agy-1", None)];
    assert_eq!(sentence(&v, now), "I go on in a moment.");
}

/// A task can name an account: while only the owner can make that one usable, they are told.
#[test]
fn a_task_that_waits_for_the_owner_is_said() {
    let now = Utc::now();
    let mut h = at_rest();
    h.task("t1", "open", "Begin.");
    let mut v = h.view();
    v.accounts[1].signed_in = false;
    let with = |mut v: View, model: &str| {
        v.tasks[0].model = Some(model.to_string());
        v
    };
    let out = "ChatGPT 1 is signed out. Enter signs in.";
    for named in ["codex", "codex-1/big"] {
        let v = with(v.clone(), named);
        assert_eq!(sentence(&v, now), out);
        assert!(matches!(enter(&mut app(v)), Some(Do::SignIn { .. })));
    }
    assert_eq!(
        sentence(&with(v.clone(), "claude"), now),
        "I go on in a moment."
    );
    let gone = "Claude 2 is not connected. Tell me how to go on.";
    assert_eq!(sentence(&with(v.clone(), "claude-2"), now), gone);
    let mut not_on = with(v.clone(), "codex");
    not_on.others = vec![not_on.accounts.remove(1)];
    let says = "ChatGPT is not selected. Select it under Accounts, or tell me how to go on.";
    assert_eq!(sentence(&not_on, now), says);

    let mut costs = with(v.clone(), "codex");
    costs.accounts[1] = paid(account("codex-1", None));
    assert!(sentence(&costs, now).starts_with("Paid extra usage is on for ChatGPT 1."));

    // Another task can start, or an agent runs.
    h.task("t2", "open", "Go on.");
    let mut two = with(h.view(), "codex");
    two.accounts = v.accounts;
    assert_eq!(sentence(&two, now), "I go on in a moment.");
    h.session("w2", None, "claude-1");
    two.sessions = h.view().sessions;
    two.tasks.pop();
    assert_eq!(sentence(&two, now), "The keeper is thinking.");
}

/// An account that rests after a failure is not used up, and the tool's own words help.
#[test]
fn a_tool_that_fails_is_said_to_fail() {
    let now = Utc::now();
    let mut h = Home::new("Do it");
    h.session("w1", None, "claude-1");
    let end = json!({"end": "failed", "words": "connection reset."});
    h.session_ended("w1", "keeper", "claude-1", end);
    let mut v = h.view();
    let until = now + TimeDelta::minutes(10);
    v.accounts = vec![closed(account("claude-1", None), until)];
    let closed = v.accounts[0].limits.closed.get_mut("").unwrap();
    closed.why = FAILED_LAST.to_string();
    let said = sentence(&v, now);
    let start = "The last session of Claude 1 failed: connection reset. I try again at ";
    assert!(said.starts_with(start), "{said}");
}

#[test]
fn the_rest_of_the_sentences() {
    let now = Utc::now();
    let mut h = at_rest();
    let nothing = "No agent is at work. Tell me how to go on.";
    assert_eq!(sentence(&h.view(), now), nothing);
    let mut down = h.view();
    down.running = false;
    assert_eq!(sentence(&down, now), "I go on in a moment.");

    h.session("w2", None, "claude-1");
    assert_eq!(sentence(&h.view(), now), "The keeper is thinking.");
    h.task("t1", "running", "Begin.");
    h.task("t2", "running", "Go on.");
    h.session("w3", Some("t1"), "codex-1");
    h.session("w4", Some("t2"), "claude-2");
    assert_eq!(sentence(&h.view(), now), "2 workers are on it.");
}

/// Whatever goes on, the last result stands under the sentence, word for word.
#[test]
fn the_last_result_stands_alone() {
    let mut h = at_rest();
    let line_after = |h: &Home, sentence: &str| {
        let rows = rows(&mut app(h.view()), (80, 24));
        // What turns beside it is no part of it.
        let at = rows.iter().position(|r| r.trim().ends_with(sentence));
        rows[at.unwrap() + 1].trim().to_string()
    };
    h.task("t1", "running", "Begin.");
    h.session("w3", Some("t1"), "codex-1");
    let task = "● Begin. ChatGPT 1";
    let line_after = |h: &Home, sentence: &str| {
        let line = line_after(h, sentence);
        line.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    assert_eq!(line_after(&h, "1 worker is on it."), task);
    assert_eq!(line_after(&h, "ChatGPT 1"), "Claude 1 61 % of 5h");
    h.call("c1", Some("t1.1"), Some("ended"), "It reads well.");
    let last = "Last result, t1.1: It reads well.";
    assert_eq!(line_after(&h, "ChatGPT 1"), last);
    // A long one is whole where there is room beside the talk.
    let long = "recall 0.912 (was 0.874), precision 0.88 (was 0.91): better on the first, worse \
        on the second";
    h.call("c2", Some("t1.2"), Some("ended"), long);
    let wide = rows(&mut app(h.view()), (120, 36));
    let side = wide.iter().filter_map(|r| r.split_once('│'));
    let said: Vec<&str> = side.flat_map(|(_, r)| r.split_whitespace()).collect();
    let last = format!("Last result, t1.2: {long}");
    assert!(said.join(" ").contains(&last), "{said:?}");
    // One that somebody ended is no result; one that failed is. One without a version is not shown.
    let failed = Some("failed, exit code 3");
    h.call("c3", Some("t2.1"), failed, "no such file");
    h.call("c4", Some("t2.1"), Some("stopped: too slow"), "half");
    h.call("c5", Some("t2.1"), Some("cut off: hx was stopped"), "half");
    h.call("c6", None, Some("ended"), "queued");
    h.call("c7", Some("t2.1"), None, "");
    let last = "Last result, t2.1: failed, exit code 3: no such file";
    assert_eq!(line_after(&h, "ChatGPT 1"), last);
}

#[test]
fn a_given_version_is_said_when_nothing_runs() {
    let now = Utc::now();
    let mut h = at_rest();
    h.message("n1", "keeper", "Here it is.", Some("t0"));
    let given = "It is on branch hx/csv-export.";
    assert_eq!(sentence(&h.view(), now), given);
    let mut v = h.view();
    v.messages[0].branch = None;
    v.messages[0].folder = Some("/x/shop-csv-export".into());
    let given = "It is in the folder shop-csv-export.";
    assert_eq!(sentence(&v, now), given);
    h.session("w2", None, "claude-1");
    assert_eq!(sentence(&h.view(), now), "The keeper is thinking.");
}

#[test]
fn what_goes_on_without_an_agent_is_said_too() {
    let now = Utc::now();
    let mut h = at_rest();
    h.call("c1", None, None, "");
    assert_eq!(sentence(&h.view(), now), "An instrument is at work.");

    let mut h = at_rest();
    h.task("t1", "open", "Begin.");
    assert_eq!(sentence(&h.view(), now), "I go on in a moment.");

    let mut h = Home::new("Do it");
    let wake = now + TimeDelta::days(3);
    h.session("w1", None, "claude-1");
    h.session_ended("w1", "keeper", "claude-1", json!({"wake_at": wake}));
    let at = wake.with_timezone(&Local).format("%-d %b %H:%M");
    assert_eq!(sentence(&h.view(), now), format!("I go on at {at}."));
}

#[test]
fn every_scene_draws_at_every_size() {
    for (name, mut app) in scenes() {
        for size in SIZES {
            let rows = rows(&mut app, size);
            let is_empty = rows.iter().all(|r| r.trim().is_empty());
            assert!(!is_empty, "{name} at {size:?}");
        }
    }
}

#[test]
fn each_screen_says_what_the_specification_says() {
    let mut said: BTreeMap<&str, String> = BTreeMap::new();
    for (name, mut app) in scenes() {
        said.insert(name, words(&mut app));
    }
    for (scene, text) in [
        (
            "accounts-none",
            "Claude ChatGPT Antigravity Add a Claude account",
        ),
        ("accounts-none", "← → choose enter sign in tab menu"),
        (
            "accounts-none",
            "Add a Claude account Enter opens the sign-in of Claude. hx does not see your \
             password. You can add several, one for work and one of your own. Switch off paid \
             extra usage in the settings of each account first: hx cannot do that for you. Agents \
             work under your own user, with full access to this Mac and the network. Nothing asks \
             you first.",
        ),
        ("accounts-looking", "Looking for accounts on this Mac [ ] "),
        (
            "accounts-first",
            "Which accounts may I use? Add + Claude + ChatGPT + Antigravity [ ] Claude 1 [ ] \
             ChatGPT 1 on this Mac on this Mac",
        ),
        ("accounts-first", "space select tab menu"),
        ("accounts-first", "Nothing asks you first."),
        (
            "accounts-selected",
            "[x] Claude 1 [ ] ChatGPT 1 on this Mac",
        ),
        ("accounts-selected", "space deselect enter next tab menu"),
        (
            "accounts",
            "[x] Claude 1 [x] ChatGPT 1 connected 5 hours Week signed out",
        ),
        ("accounts", " 61 % "),
        ("accounts", " 20 % "),
        ("accounts", "ChatGPT 1 Signed out. Enter signs in."),
        (
            "accounts-first",
            "Claude 1 not selected on this Mac Switch off paid",
        ),
        (
            "accounts-odd",
            "[x] Claude 1 ●●●●●●···· 61 % Claude 1 ●●········ 20 % [x] Claude 2 ●●●●●●●●●● 100 % \
             Claude 2 ●●●······· 33 % [x] ChatGPT 1 ●●●●●●●●·· 78 % ChatGPT 1 5h or week [x] \
             ChatGPT 2 signed out [ ] Antigravity 1 paid usage on [ ] Antigravity 2 not known",
        ),
        ("accounts-odd", "Claude 1 me@home.example 5 hours: again "),
        ("accounts-odd", "At work: 1 worker"),
        ("accounts-many", "At work: 1 worker"),
        ("accounts-full", "me@work.example Used up until "),
        ("accounts-unnamed", "ChatGPT 1 me@home.example An hx from "),
        ("accounts-unnamed", "and not which limit it is."),
        (
            "accounts-paid",
            "Antigravity 1 not selected me@work.example Paid extra usage is on. Switch it off in \
             its settings; I check again.",
        ),
        (
            "accounts-add",
            "Add a ChatGPT account Enter opens the sign-in",
        ),
        ("accounts-add", "enter sign in esc back"),
        ("accounts", "space deselect enter sign in esc back"),
        (
            "keeper",
            "Account ‹ Any account › Model The usual one Effort The usual one While it",
        ),
        (
            "keeper-set",
            "Account Claude Model ‹ Big 5 › Effort The usual one",
        ),
        (
            "goal",
            "What do you want? In shop, from the last commit (a1b2c3d).",
        ),
        (
            "goal",
            "export/. Keeper: any account, with its usual model. Tab changes it.",
        ),
        (
            "talk-thinking",
            "Chat Workers Instruments Accounts Settings › Show that every even number",
        ),
        ("talk-thinking", "The keeper is thinking. "),
        ("talk", "● Before I build anything:"),
        ("work", "2 workers are on it. ● Write dates"),
        (
            "work",
            "● Write dates and prices the way the page shows them. Claude 1 ●",
        ),
        (
            "work",
            "○ Look at the old pages with the new button on them. Last result, t1.1: 41 of 44 \
             checks pass",
        ),
        (
            "steps",
            "- rows.py reads each order twice ● Running ./ask task \"Read each order once.\"",
        ),
        ("steps", "The keeper is thinking: "),
        ("steps", ", 24.5k tokens"),
        ("workers", "● t3 Give an empty list its own file"),
        ("workers", "ChatGPT 1 "),
        ("workers", "● Running python -m pytest checks/empty.py"),
        (
            "settings",
            "Keeper any account, with its usual model Stop End this",
        ),
        ("dropped", "Not in use any more: It counted one list twice."),
        ("page", "Settings http://localhost:4711"),
        ("page-trouble", "Settings Dashboard is down"),
        ("history", "Instruments bench "),
        (
            "history",
            "Counts the checks that pass, the empty list once. page ",
        ),
        ("history", "Shows the checks. bench "),
        (
            "history",
            "Not in use any more: It counted one list twice. bench ",
        ),
        ("papers", "What changed since "),
        ("given", "It is on branch hx/csv-export."),
        ("paid", "Paid extra usage is on for Claude 1."),
        ("stopped", "Stopped. Enter goes on."),
        ("signed-out", "ChatGPT 1 is signed out. Enter signs in."),
        ("message", "Nothing was changed."),
    ] {
        assert!(said[scene].contains(text), "{scene}: {}", said[scene]);
    }
    // The keeper's question is whole on a small screen, above what it did afterwards.
    let question = &said["question"];
    let (before, _) = question
        .split_once("24.5k tokens, 1 instrument set")
        .unwrap();
    assert!(before.contains("I take plain numbers."), "{question}");
    let many = &said["many"];
    assert_eq!(many.matches("Instrument ").count(), 6, "{many}");
    for scene in ["work", "stopped"] {
        assert!(!said[scene].contains("localhost"), "none is online");
    }
    assert!(
        !said["work"].contains("More."),
        "only the first line of a task"
    );
}

#[test]
fn the_long_and_the_odd_stay_on_the_screen() {
    let odd = "日本語 \u{1b}[2J\u{202e} e\u{301} 👩\u{200d}🚀\t\u{7} ".repeat(400);
    let mut h = Home::new(&"goal ".repeat(500));
    h.session("w1", None, "claude-1");
    h.message("n1", "keeper", &odd, None);
    let mut odd_talk = app(h.view());
    h.instrument("o1", "bench", "in_use", &odd);
    h.page("o2");
    let lines: Vec<String> = (0..200).map(|i| format!("line {i}")).collect();
    h.message("n2", "keeper", &lines.join("\n"), None);
    let mut talk = app(h.view());
    for i in 1..40 {
        h.task(&format!("t{i}"), "open", &odd);
    }
    let mut work = app(h.view());
    let mut far = app(no_goal(&[
        "claude-1", "claude-2", "codex-1", "codex-2", "agy-1",
    ]));
    choose(&mut far, "Accounts");
    press(&mut far, &[KeyCode::Down; 20]);
    for size in SIZES {
        for app in [&mut odd_talk, &mut talk, &mut work, &mut far] {
            rows(app, size);
        }
    }
    for size in &SIZES[..SIZES.len() - 1] {
        let far = rows(&mut far, *size).join("\n");
        assert!(far.contains("Add an Antigravity account"), "{far}");
        let work = rows(&mut work, *size).join("\n");
        assert!(work.contains("more"), "{work}");
    }

    // It scrolls to its start and no further.
    let end = rows(&mut talk, (80, 24));
    assert!(end.join("\n").contains("line 199"), "{end:#?}");
    for _ in 0..300 {
        press(&mut talk, &[KeyCode::PageUp]);
        rows(&mut talk, (80, 24));
    }
    let start = rows(&mut talk, (80, 24));
    assert!(start.join("\n").contains("› goal goal"), "{start:#?}");
    press(&mut talk, &[KeyCode::PageDown]);
    assert_ne!(rows(&mut talk, (80, 24)), start);
    // What is typed is long too: its end is in sight.
    work.composer.insert(&"many words ".repeat(300));
    work.composer.insert("the end");
    for size in &SIZES[..SIZES.len() - 1] {
        assert!(rows(&mut work, *size).join(" ").contains("end"));
    }
}

/// Every file under a folder with its bytes.
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut all = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(files(&path));
            all.insert(path.display().to_string(), Vec::new());
        } else {
            let bytes = std::fs::read(&path).unwrap();
            all.insert(path.display().to_string(), bytes);
        }
    }
    all
}

#[test]
fn looking_writes_nothing() {
    let mut h = at_rest();
    h.instrument("o1", "bench", "in_use", "Six checks.");
    h.message("n1", "keeper", "Look at it.", Some("t0"));
    let before = files(h.dir.path());
    let mut app = app(h.view());
    for code in [
        KeyCode::Tab,
        KeyCode::Down,
        KeyCode::Esc,
        KeyCode::Esc,
        KeyCode::Down,
        KeyCode::Esc,
        KeyCode::Char('x'),
        KeyCode::Up,
    ] {
        press(&mut app, &[code]);
        words(&mut app);
        app.show(h.view());
    }
    assert_eq!(files(h.dir.path()), before);
}

#[test]
fn the_records_are_read_as_they_are() {
    let mut h = Home::new("Write \"it\"\nin two lines");
    h.message("n1", "keeper", "Here.", Some("t0"));
    h.instrument("o1", "bench", "in_use", "Six.");
    h.instrument("o2", "bench", "dropped", "Wrong.");
    let dir = h.dir.path().to_path_buf();
    let v = read_goal(&dir).unwrap();
    assert_eq!(v.goal.as_deref(), Some("Write \"it\"\nin two lines"));
    assert_eq!((v.instruments.len(), v.port), (2, None));
    assert_eq!((v.stopped, v.running, v.trouble), (false, false, None));
    assert_eq!(v.home.as_deref(), Some(dir.as_path()));

    std::fs::write(dir.join("STOP"), "").unwrap();
    std::fs::create_dir_all(dir.join("log")).unwrap();
    std::fs::write(dir.join("log/trouble"), "Something broke: x.\n").unwrap();
    let v = read_goal(&dir).unwrap();
    assert_eq!(
        (v.stopped, v.trouble.as_deref()),
        (true, Some("Something broke: x."))
    );
    // It is over once an engine runs again.
    let engine = std::fs::File::create(dir.join("supervisor.lockfile")).unwrap();
    engine.lock().unwrap();
    let v = read_goal(&dir).unwrap();
    assert_eq!((v.running, v.trouble), (true, None));
    drop(engine);

    // A page that does not answer is no trouble of the goal.
    h.page("o3");
    std::fs::create_dir_all(dir.join("services/page")).unwrap();
    std::fs::write(
        dir.join("services/page/trouble"),
        "Another program uses it.",
    )
    .unwrap();
    assert_eq!(read_goal(&dir).unwrap().port, None, "it goes with Stop");
    std::fs::remove_file(dir.join("STOP")).unwrap();
    let v = read_goal(&dir).unwrap();
    assert_eq!(v.port, Some(4711));
    assert_eq!(v.trouble.as_deref(), Some("Something broke: x."));
    assert_eq!(v.page_trouble.as_deref(), Some("Another program uses it."));
    // One that is only a text has no address.
    h.instrument("o4", "page", "in_use", "Later.");
    assert_eq!(read_goal(&dir).unwrap().port, None);
}

#[test]
fn the_history_shows_the_files_and_what_changed() {
    let mut h = at_rest();
    h.instrument("o1", "bench", "in_use", "Counts.");
    h.files(
        "o1",
        &[("run", "#!/bin/sh\necho 4\n"), ("checks/a", "one\n")],
    );
    h.instrument("o2", "bench", "dropped", "It was wrong.");
    h.instrument("o3", "bench", "in_use", "Counts again.");
    h.instrument("o4", "queue", "in_use", "One at a time.");
    h.files("o4", &[("serve", "#!/bin/sh\n")]);
    h.instrument("o5", "bench", "in_use", "Counts the same.");
    h.files("o5", &[("run", "#!/bin/sh\necho 5\n")]);
    h.files(
        "o3",
        &[("run", "#!/bin/sh\necho 5\n"), ("checks/a", "one\n")],
    );
    let folder = |id: &str| h.dir.path().join("instruments").join(id);
    std::fs::write(folder("o3").join("picture"), [0xcf, 0xfa, 0xed, 0xfe]).unwrap();
    // A link may lead out of the instrument: where it leads is said, and nothing of what is there.
    let outside = h.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("words"), "far away").unwrap();
    symlink("nowhere", folder("o1").join("data")).unwrap();
    symlink(&outside, folder("o3").join("data")).unwrap();
    let all = h.view().instruments;
    let read = |id| papers(h.dir.path(), &all, id).unwrap();
    let first = "Counts.\n\nchecks/a\n\none\n\ndata\n\n-> nowhere\n\nrun\n\n#!/bin/sh\necho 4";
    assert_eq!(read("o1"), first);
    assert_eq!(read("o2"), "It was wrong.");
    let third = read("o3");
    assert!(
        third.contains("\n\npicture\n\nIt is not a text."),
        "{third}"
    );
    let (_, rest) = third.split_once("What changed since ").unwrap();
    let since = clock(all[0].at, Utc::now());
    assert!(rest.starts_with(&format!("{since}\n\n")), "{rest}");
    let (changed, _) = rest
        .split_once("\n\nchecks/a\n\n")
        .expect("the files come after it");
    assert!(changed.contains("\n-echo 4\n+echo 5"), "{changed}");
    assert!(changed.contains("Only in o3: picture") && !changed.contains("checks"));
    assert!(changed.contains("o3/data"), "the link leads elsewhere now");
    let leads = format!("\n\ndata\n\n-> {}\n\n", outside.display());
    assert!(third.contains(&leads), "{third}");
    assert!(!third.contains("words") && !third.contains("far away"));

    // Each is held against the one before of its own name.
    assert!(!read("o4").contains("What changed"));
    assert!(read("o5").contains("Only in o3: checks"));

    // Enter on a row reads it, and Esc leads back to the row.
    let mut a = app(h.view());
    assert_eq!(choose(&mut a, "Instruments"), None);
    press(&mut a, &[KeyCode::Down; 3]);
    assert_eq!(enter(&mut a), Some(Do::Read("o2".into())));
    a.show_papers("It was wrong.".to_string());
    assert!(words(&mut a).contains("Settings It was wrong."));
    press(&mut a, &[KeyCode::Esc]);
    assert_eq!(enter(&mut a), Some(Do::Read("o2".into())));
    press(&mut a, &[KeyCode::Esc]);
    assert!(words(&mut a).contains("› Do it"));
}

#[test]
fn enter_agrees_only_to_what_has_been_in_sight() {
    let enter_now = |a: &mut App| a.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let mut v = at_rest().view();
    v.stopped = true;
    let mut a = app(v.clone());
    assert_eq!(enter_now(&mut a), None, "nothing was drawn yet");
    words(&mut a);
    assert_eq!(enter_now(&mut a), None, "too soon");
    assert_eq!(enter(&mut a), Some(Do::GoOn));

    // Something else takes its place under the finger.
    v.stopped = false;
    v.accounts.truncate(1);
    v.accounts[0].signed_in = false;
    a.show(v);
    words(&mut a);
    assert_eq!(enter_now(&mut a), None);
    // Time that passes behind the menu does not count.
    press(&mut a, &[KeyCode::Tab]);
    words(&mut a);
    a.now += TimeDelta::seconds(9);
    press(&mut a, &[KeyCode::Esc]);
    words(&mut a);
    assert_eq!(enter_now(&mut a), None);
    assert!(matches!(enter(&mut a), Some(Do::SignIn { .. })));
}

#[test]
fn typing_talks_to_the_keeper() {
    let mut v = at_rest().view();
    v.stopped = true;
    let mut a = app(v);
    a.paste("make it seven\nand quick\n");
    assert_eq!(
        a.composer.text(),
        "make it seven\nand quick\n",
        "no paste sends"
    );
    // Also from another part of the window.
    let said = Do::Say("make it seven\nand quick\nand red!".into());
    press(&mut a, &[KeyCode::Tab]);
    a.paste("and red");
    press(&mut a, &[KeyCode::Tab, KeyCode::Char('!')]);
    assert_eq!(enter(&mut a), Some(said), "words, and not a yes");

    let mut a = app(no_goal(&["claude-1"]));
    assert_eq!(enter(&mut a), None);
    let keys: Vec<KeyCode> = "Do it".chars().map(KeyCode::Char).collect();
    press(&mut a, &keys);
    assert_eq!(enter(&mut a), Some(Do::Start("Do it".into())));
}

/// Nothing that is typed is lost while something is on its way, or when it does not arrive.
#[test]
fn the_owner_can_write_on_while_a_message_is_sent() {
    let mut a = app(at_rest().view());
    let send = |a: &mut App, typed: &str| {
        a.paste(typed);
        let act = enter(a).unwrap();
        assert_eq!(act, Do::Say(typed.to_string()));
        a.begin(&act);
        assert!(words(a).contains(typed), "it is still seen");
    };
    send(&mut a, "Use commas");
    a.paste("and keep");
    press(&mut a, &[KeyCode::Char('!'), KeyCode::Enter, KeyCode::Esc]);
    assert_eq!(a.composer.text(), "and keep!");
    a.end(None);
    assert_eq!(a.composer.text(), "and keep!");
    assert!(!words(&mut a).contains("Use commas"));

    a.composer = Default::default();
    send(&mut a, "Use commas");
    a.paste("and keep");
    a.end(Some("No answer yet. Try once more.".to_string()));
    assert_eq!(a.composer.text(), "Use commas\nand keep");
    assert!(words(&mut a).contains("No answer yet."));
}

#[test]
fn a_paste_that_is_too_long_is_said_to_be() {
    let mut a = app(no_goal(&["claude-1"]));
    a.paste(&"x".repeat(8_000));
    assert!(!words(&mut a).contains("did not fit"));
    a.paste("12345");
    assert!(words(&mut a).contains("The last 5 characters did not fit."));
}

#[test]
fn what_is_read_stays_in_sight() {
    let mut h = at_rest();
    let lines: Vec<String> = (0..60).map(|i| format!("line {i}.")).collect();
    h.message("n1", "keeper", &lines.join("\n"), None);
    let mut a = app(h.view());
    a.paste("one\ntwo\nthree");
    words(&mut a);
    press(&mut a, &[KeyCode::Up, KeyCode::Up, KeyCode::Char('!')]);
    assert_eq!(a.composer.text(), "one!\ntwo\nthree");
    press(&mut a, &[KeyCode::Down; 2]);
    assert!(words(&mut a).contains(" line 59."), "nothing has scrolled");
    press(&mut a, &[KeyCode::PageUp]);
    assert!(!words(&mut a).contains(" line 59."));
    // What comes meanwhile does not move what is read.
    let read = |a: &mut App| {
        let all = rows(a, (80, 24));
        all.into_iter()
            .filter_map(|r| r.split_once(" line ").map(|(_, r)| r[..9].to_string()))
            .collect::<Vec<_>>()
    };
    let before = read(&mut a);
    h.message("n2", "keeper", "And one more.", None);
    a.show(h.view());
    assert_eq!(read(&mut a), before);
    // What is sent brings the end back.
    enter(&mut a);
    assert!(words(&mut a).contains("And one more."));
}

#[test]
fn up_brings_back_what_the_owner_said() {
    let mut h = at_rest();
    h.message("n1", "owner", "First\nand more.", None);
    h.message("n2", "keeper", "An answer.", None);
    h.message("n3", "owner", "Again.", None);
    h.message("n4", "owner", "Again.", None);
    let mut a = app(h.view());
    let mut goes = |code, to: &str| {
        words(&mut a);
        press(&mut a, &[code]);
        assert_eq!(a.composer.text(), to);
    };
    let (up, down) = (KeyCode::Up, KeyCode::Down);
    goes(down, "");
    goes(KeyCode::Char('x'), "x");
    // What was said twice in a row comes once, and in a longer one Up goes through its lines.
    goes(up, "Again.");
    goes(up, "First\nand more.");
    goes(up, "First\nand more.");
    goes(up, "Do it");
    goes(up, "Do it");
    goes(down, "First\nand more.");
    goes(down, "Again.");
    goes(down, "x");
    goes(down, "x");
    // What was changed is new writing, and is not lost.
    goes(up, "Again.");
    goes(KeyCode::Char('!'), "Again.!");
    goes(up, "Again.");
    goes(down, "Again.!");
    goes(up, "Again.");
    assert_eq!(enter(&mut a), Some(Do::Say("Again.".into())));
    // Before there is a goal nothing was said.
    let mut a = app(no_goal(&["claude-1"]));
    a.paste("A goal");
    words(&mut a);
    press(&mut a, &[up]);
    assert_eq!(a.composer.text(), "A goal");
}

#[test]
fn the_settings_have_what_can_be_done_now() {
    let shown = |view: View| {
        let mut a = app(view);
        press(&mut a, &[KeyCode::BackTab]);
        let rows = settings(&mut a).join(" ");
        rows.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let mut h = at_rest();
    let first = "Keeper any account, with its usual model Stop";
    let last = "End this, start something new Leave, work goes on";
    assert_eq!(shown(h.view()), format!("{first} {last}"));
    let quiet = h.view();
    h.page("o3");
    let page = "Open the dashboard http://localhost:4711";
    assert_eq!(shown(h.view()), format!("{first} {page} {last}"));
    let open = Some(Do::OpenPage(4711));
    assert_eq!(choose(&mut app(h.view()), "Open the dashboard"), open);
    assert_eq!(click(&mut app(h.view()), "http://localhost:4711"), open);
    let mut v = quiet.clone();
    v.stopped = true;
    let stopped = shown(v);
    assert!(stopped.contains("Go on") && !stopped.contains("work goes on"));
    let mut none = app(no_goal(&["claude-1"]));
    press(&mut none, &[KeyCode::Tab]);
    let none = panel_rows(&mut none);
    assert_eq!(none, ["Go back", "Accounts", "Keeper", "Leave"]);

    let mut a = app(quiet.clone());
    assert_eq!(choose(&mut a, "Stop"), Some(Do::Stop));
    assert_eq!(choose(&mut a, "Leave"), Some(Do::Leave));
    // One click chooses, and a second one does it.
    click(&mut a, "Settings");
    assert_eq!(click(&mut a, "Stop"), None);
    assert_eq!(click(&mut a, "Stop"), Some(Do::Stop));
    assert_eq!(choose(&mut a, "End this"), Some(Do::End));

    // What is chosen stays chosen when rows appear above it, and nothing takes its place.
    press(&mut a, &[KeyCode::BackTab]);
    press(&mut a, &[KeyCode::Down; 9]);
    a.show(h.view());
    assert_eq!(enter(&mut a), Some(Do::Leave));
    press(&mut a, &[KeyCode::Up; 9]);
    press(&mut a, &[KeyCode::Down]);
    let mut stopped = h.view();
    stopped.stopped = true;
    a.show(stopped);
    assert_eq!(enter(&mut a), None, "not Go on in the place of Stop");
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(a.key(ctrl_c), Some(Do::Leave));
}

const SPACE: KeyCode = KeyCode::Char(' ');

fn choice(of: &[(&str, bool)]) -> Option<Do> {
    let of = of.iter().map(|(id, on)| (id.to_string(), *on));
    Some(Do::Select {
        boxes: of.collect(),
        stop: false,
    })
}

#[test]
fn an_account_is_added_and_then_enter_goes_on() {
    let vendor = ProviderKind::Codex;
    let sign_in = |account: Option<&str>| {
        let account = account.map(String::from);
        Some(Do::SignIn { vendor, account })
    };
    let mut a = app(no_goal(&[]));
    press(&mut a, &[KeyCode::Down]);
    assert_eq!(enter(&mut a), sign_in(None));

    // It is there with the next look, selected, and Enter on it goes on. Esc does not.
    a.connected(&account("codex-1", None));
    a.show(no_goal(&[]));
    a.show(no_goal(&["codex-1"]));
    let said = words(&mut a);
    assert!(said.contains("[x] ChatGPT 1 connected"), "{said}");
    assert!(said.contains("ChatGPT 1 is connected."), "{said}");
    press(&mut a, &[KeyCode::Tab]);
    assert!(panel_rows(&mut a).join(" ").starts_with("Go back Leave"));
    press(&mut a, &[KeyCode::Esc]);
    assert!(words(&mut a).contains("space deselect enter next tab menu"));
    assert_eq!(enter(&mut a), None);
    assert!(words(&mut a).contains("What do you want?"));

    // An account that lost its sign-in is asked for by its name.
    let mut v = at_rest().view();
    v.accounts.remove(0);
    v.accounts[0].signed_in = false;
    let mut a = app(v);
    assert!(words(&mut a).contains("ChatGPT 1 is signed out. Enter signs in."));
    assert_eq!(enter(&mut a), sign_in(Some("codex-1")));
}

#[test]
fn the_space_bar_selects_and_enter_makes_it_so() {
    let mut v = no_goal(&[]);
    v.others = vec![here("codex-1"), here("claude-1")];
    let mut a = app(v.clone());
    assert_eq!(enter(&mut a), None);
    assert!(words(&mut a).contains("Select an account first, with the space bar."));
    press(&mut a, &[SPACE, KeyCode::Down, SPACE, SPACE]);
    let said = words(&mut a);
    assert!(
        said.contains("[x] Claude 1 [ ] ChatGPT 1 on this Mac"),
        "{said}"
    );
    // A look that comes meanwhile changes no box.
    a.show(v);
    assert_eq!(enter(&mut a), choice(&[("claude-1", true)]));
    a.leave_accounts();
    let mut v = no_goal(&[]);
    v.accounts = vec![Account {
        selected: true,
        ..here("claude-1")
    }];
    v.others = vec![here("codex-1")];
    a.show(v);
    assert!(words(&mut a).contains("What do you want?"));

    // From the panel: Esc leaves everything as it was.
    choose(&mut a, "Accounts");
    press(&mut a, &[SPACE]);
    assert!(words(&mut a).contains("[ ] Claude 1"));
    assert_eq!(enter(&mut a), None, "one has to be selected");
    press(&mut a, &[KeyCode::Esc]);
    assert!(words(&mut a).contains("What do you want?"));
    choose(&mut a, "Accounts");
    assert!(words(&mut a).contains("[x] Claude 1"));
    press(&mut a, &[SPACE, KeyCode::Down, SPACE]);
    let other = choice(&[("claude-1", false), ("codex-1", true)]);
    assert_eq!(enter(&mut a), other);
}

/// With agents at work on it, the owner says what becomes of them.
#[test]
fn an_account_can_be_taken_out_during_work() {
    let mut h = at_rest();
    h.task("t1", "running", "One.");
    h.task("t2", "running", "Two.");
    h.session("w8", Some("t1"), "claude-1");
    h.session("w9", Some("t2"), "codex-1");
    let v = h.view();
    let take_out = |a: &mut App| {
        choose(a, "Accounts");
        press(a, &[SPACE]);
        assert_eq!(enter(a), None);
    };
    let boxes = BTreeMap::from([("claude-1".to_string(), false)]);
    let select = |stop| {
        let boxes = boxes.clone();
        Some(Do::Select { boxes, stop })
    };
    let mut a = app(v.clone());
    take_out(&mut a);
    let said = in_front(&mut a);
    let says = "1 worker is at work with Claude 1. What they have done is kept either way. Let \
        them finish Stop them now, in every project Go back";
    assert!(said.contains(says), "{said}");
    assert_eq!(enter(&mut a), select(false));
    a.leave_accounts();
    take_out(&mut a);
    press(&mut a, &[KeyCode::Down]);
    assert_eq!(enter(&mut a), select(true));
    a.leave_accounts();
    // Going back keeps the boxes.
    take_out(&mut a);
    press(&mut a, &[KeyCode::Down; 2]);
    assert_eq!(enter(&mut a), None);
    assert!(words(&mut a).contains("[ ] Claude 1"));

    // They end while the owner reads the question: it is gone, and the boxes are not.
    let mut ended = v.clone();
    ended.sessions.retain(|s| s.account != "claude-1");
    press(&mut a, &[KeyCode::Enter]);
    assert!(in_front(&mut a).contains("1 worker is at work"));
    a.show(ended);
    let said = words(&mut a);
    assert!(
        said.contains("[ ] Claude 1") && !said.contains("At work"),
        "{said}"
    );
    a.show(v.clone());

    // Nobody is asked when nobody is at work on it.
    let mut other = v.clone();
    other.sessions.retain(|s| s.account != "claude-1");
    a.show(other);
    assert_eq!(enter(&mut a), select(false));
    // The keeper counts too.
    h.session("w10", None, "claude-1");
    let mut a = app(h.view());
    take_out(&mut a);
    let said = in_front(&mut a);
    let both = "The keeper and 1 worker are at work with Claude 1.";
    assert!(said.contains(both), "{said}");
}

/// An account that is found above the chosen row does not take its place under the finger.
#[test]
fn accounts_that_are_found_come_first() {
    let mut found = no_goal(&[]);
    found.others = vec![here("claude-1")];
    let mut a = app(no_goal(&[]));
    a.show_looking(true);
    words(&mut a);
    a.show(found.clone());
    assert!(words(&mut a).contains("space select"), "the first row");
    let mut a = app(no_goal(&[]));
    press(&mut a, &[KeyCode::Down]);
    a.show(found);
    let vendor = ProviderKind::Codex;
    let account = None;
    assert_eq!(enter(&mut a), Some(Do::SignIn { vendor, account }));
}

#[test]
fn accounts_from_the_panel_lead_back_even_when_all_are_signed_out() {
    let mut v = at_rest().view();
    v.accounts.iter_mut().for_each(|a| a.signed_in = false);
    let mut a = app(v);
    choose(&mut a, "Accounts");
    assert!(words(&mut a).contains("Which accounts may I use?"));
    let sign_in = Do::SignIn {
        vendor: ProviderKind::Claude,
        account: Some("claude-1".into()),
    };
    assert_eq!(enter(&mut a), Some(sign_in));
    // One that is not wanted needs no sign-in.
    press(&mut a, &[SPACE]);
    assert_eq!(enter(&mut a), None);
    press(&mut a, &[KeyCode::Esc]);
    assert!(words(&mut a).contains("Claude 1 is signed out."));
}

#[test]
fn the_owner_says_who_the_keeper_is() {
    let keeper = |who: &str| Some(Do::Keeper(Some(who.to_string())));
    let (left, right, down) = (KeyCode::Left, KeyCode::Right, KeyCode::Down);
    let mut a = app(no_goal(&["claude-1", "claude-2", "codex-1"]));
    let open = |a: &mut App| assert_eq!(choose(a, "Keeper"), Some(Do::AskModels));
    open(&mut a);
    assert_eq!(enter(&mut a), Some(Do::Keeper(None)));

    open(&mut a);
    press(&mut a, &[down, right, down, right]);
    let said = words(&mut a);
    let nothing = "Model The usual one Effort The usual one";
    assert!(said.contains(nothing) && !said.contains('‹'), "{said}");
    press(&mut a, &[KeyCode::Up; 2]);
    press(&mut a, &[right, down]);
    assert!(words(&mut a).contains("Account Claude Model One moment"));
    a.show_models(ProviderKind::Claude, Some(models()));
    press(&mut a, &[right, down, right, right]);
    let said = words(&mut a);
    assert!(said.contains("Model Big 5 Effort ‹ high ›"), "{said}");
    // The smaller one cannot think that hard. The other account of the tool keeps the model.
    press(&mut a, &[KeyCode::Up, right]);
    assert!(words(&mut a).contains("Model ‹ Small 5 › Effort The usual one"));
    // Which one that is, where the model has it.
    press(&mut a, &[left]);
    let said = words(&mut a);
    assert!(
        said.contains("Model ‹ Big 5 › Effort The usual one, high"),
        "{said}"
    );
    press(&mut a, &[right]);
    press(
        &mut a,
        &[left, down, left, KeyCode::Up, KeyCode::Up, right, right],
    );
    assert_eq!(enter(&mut a), keeper("claude-2/big@max"));

    // Another tool has other models, and one that is silent is said to be.
    let mut v = no_goal(&["claude-1", "codex-1"]);
    v.keeper = Some("claude/old@high".to_string());
    a.show(v.clone());
    assert!(words(&mut a).contains("Keeper: Claude, old, high. Tab changes it."));
    open(&mut a);
    assert!(words(&mut a).contains("Model old Effort"));
    // While a tool has not answered, or did not, what is set stays.
    a.show_models(ProviderKind::Claude, None);
    press(&mut a, &[down, right, down, right]);
    assert!(words(&mut a).contains("Model old Effort high"));
    press(&mut a, &[KeyCode::Up, KeyCode::Up, right]);
    a.show_models(ProviderKind::Codex, None);
    let said = words(&mut a);
    assert!(
        said.contains("Account ‹ ChatGPT › Model The usual one"),
        "{said}"
    );
    assert!(
        said.contains("ChatGPT did not tell me its models."),
        "{said}"
    );
    assert_eq!(enter(&mut a), keeper("codex"));
    // Esc changes nothing.
    open(&mut a);
    press(&mut a, &[right, KeyCode::Esc]);
    assert!(words(&mut a).contains("Keeper: Claude, old, high."));
    // An account that is not selected any more is still said to be the one.
    v.keeper = Some("claude-9".to_string());
    a.show(v);
    open(&mut a);
    assert!(words(&mut a).contains("Account ‹ Claude 9 ›"));
}

#[test]
fn an_old_use_is_not_shown() {
    let mut v = no_goal(&["claude-1"]);
    let limits = &mut v.accounts[0].limits;
    let over = Some(Utc::now() - TimeDelta::minutes(1));
    (limits.used, limits.resets_at) = (Some(0.9), over);
    let mut a = app(v.clone());
    choose(&mut a, "Accounts");
    let said = words(&mut a);
    assert!(said.contains("[x] Claude 1 connected not known"), "{said}");
    assert!(!said.contains(['%', '█', '▀', '▄']), "{said}");
    // The other limit goes on.
    let window = |used, resets_at| Window { used, resets_at };
    v.accounts[0].limits.windows = [
        (FIVE_HOURS.to_string(), window(0.9, over)),
        (WEEK.to_string(), window(0.5, None)),
    ]
    .into();
    a.show(v);
    let said = words(&mut a);
    let row = "[x] Claude 1 connected 5 hours Week not known";
    assert!(said.contains(row), "{said}");
    assert!(said.contains(" 50 %") && !said.contains("90 %"), "{said}");
}

/// Whose an account is and how much of it is used, as its tool says it.
#[test]
fn the_accounts_in_sight_are_asked_about_themselves() {
    let mut v = no_goal(&["claude-1"]);
    v.accounts[0].limits.used = Some(0.5);
    v.others = vec![here("codex-1"), account("agy-1", None)];
    v.others[1].signed_in = false;
    let mut a = app(v.clone());
    assert!(a.to_ask().is_empty(), "nobody looks at them");
    choose(&mut a, "Accounts");
    let ids = |all: Vec<Account>| all.into_iter().map(|a| a.id).collect::<Vec<_>>();
    assert_eq!(ids(a.to_ask()), ["claude-1", "codex-1"]);
    a.now += TimeDelta::hours(1);
    assert!(a.to_ask().is_empty(), "they are being asked");
    let said = words(&mut a);
    assert!(
        said.contains("[ ] ChatGPT 1") && said.contains("asking…"),
        "{said}"
    );

    a.show_address("claude-1", Some("me@home.example".into()));
    a.show_address("codex-1", None);
    let said = words(&mut a);
    // An hx from before noted one limit and not which: it is there once, and it says so.
    assert!(said.contains("5h or week"), "{said}");
    assert!(said.contains("me@home.example"), "{said}");
    assert!(said.contains("not known") && !said.contains("asking…"));
    let low = rows(&mut a, (60, 20)).join("\n");
    assert_eq!(low.matches("50 %").count(), 1, "{low}");
    assert!(a.to_ask().is_empty());
    a.now += TimeDelta::minutes(6);
    assert_eq!(ids(a.to_ask()), ["claude-1", "codex-1"]);
    // One that does not answer this time is still the same one.
    a.show_address("claude-1", None);
    assert!(words(&mut a).contains("me@home.example"));
    // After a new sign-in it may be another.
    a.connected(&v.accounts[0]);
    assert!(!words(&mut a).contains("me@home.example"));
}

/// What stands in bold on lifted ground, under the names of the parts: what is chosen.
fn lifted(a: &mut App, (w, h): (u16, u16)) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| a.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let is_chosen = |x, y| {
        let cell = &buf[(x, y)];
        cell.bg == LIFT && cell.modifier.contains(Modifier::BOLD)
    };
    let row = |y| {
        (0..w).map(move |x| {
            if is_chosen(x, y) {
                buf[(x, y)].symbol()
            } else {
                " "
            }
        })
    };
    let all: Vec<String> = (1..h).map(|y| row(y).collect()).collect();
    let words = all.iter().flat_map(|r| r.split_whitespace());
    words.collect::<Vec<_>>().join(" ")
}

fn scene(name: &str) -> App {
    let mut all = scenes().into_iter();
    all.find(|(n, _)| *n == name).unwrap().1
}

/// Every arrow leads through the accounts and what can be added, in every form of the page, and the
/// chosen one is always in sight.
#[test]
fn moving_through_the_accounts_shows_each() {
    let mut a = scene("accounts-odd");
    let said = words(&mut a);
    let two_hours = clock(a.now + TimeDelta::minutes(130), a.now);
    let starts = if two_hours.contains(' ') { "on" } else { "at" };
    let again = format!("again {starts} {two_hours}");
    assert!(said.contains(&again), "{said}");
    assert!(!said.contains("Switch off paid"), "it is in use");
    let adds = ["+ Claude", "+ ChatGPT", "+ Antigravity"];
    let odd = [
        "[x] Claude 1",
        "[x] Claude 2",
        "[x] ChatGPT 1",
        "[x] ChatGPT 2",
        "[ ] Antigravity 1",
        "[ ] Antigravity 2",
    ];
    let many = [&odd[..4], &["[x] Antigravity 1"]].concat();
    let ways = [
        (KeyCode::Down, KeyCode::Up),
        (KeyCode::Right, KeyCode::Left),
    ];
    for (name, there) in [("accounts-odd", &odd[..]), ("accounts-many", &many)] {
        for (next, back) in ways {
            let mut a = scene(name);
            let names = [there, &adds].concat();
            for name in &names {
                for size in &SIZES[..SIZES.len() - 1] {
                    let chosen = lifted(&mut a, *size);
                    assert!(chosen.starts_with(name), "{name} at {size:?}: {chosen}");
                }
                press(&mut a, &[next]);
            }
            for name in names.iter().rev() {
                assert!(lifted(&mut a, (80, 24)).starts_with(name), "{name}");
                press(&mut a, &[back]);
            }
        }
    }
    // Far more than there is room for.
    let ids: Vec<String> = (1..=20).map(|n| format!("claude-{n}")).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut a = app(no_goal(&ids));
    choose(&mut a, "Accounts");
    for n in 1..=20 {
        for size in &SIZES[..SIZES.len() - 1] {
            let chosen = lifted(&mut a, *size);
            let name = format!("[x] Claude {n}");
            assert!(chosen.starts_with(&name), "{name} at {size:?}: {chosen}");
        }
        press(&mut a, &[KeyCode::Down]);
    }
    // In a small window what is said about it scrolls, and the next one begins at its start.
    let mut a = scene("accounts-add");
    let start = rows(&mut a, (40, 12));
    press(&mut a, &[KeyCode::PageDown]);
    assert_ne!(rows(&mut a, (40, 12)), start);
    press(&mut a, &[KeyCode::Up]);
    assert!(rows(&mut a, (40, 12))
        .join(" ")
        .contains("Add a Claude account"));
}

/// The owner: "show all usages at once".
#[test]
fn how_much_is_used_of_every_account_is_in_sight_at_once() {
    let five = [61, 20, 53, 0, 9, 82, 76, 100, 36];
    let eight = [44, 92, 27, 68, 5, 12];
    for (name, numbers, least) in [
        ("accounts-many", five.to_vec(), (60, 20)),
        ("accounts-eight", [&five[..], &eight].concat(), (80, 24)),
    ] {
        let mut a = scene(name);
        for size in [(110, 32), (80, 24), least] {
            let all = rows(&mut a, size).join("\n");
            for n in &numbers {
                assert!(all.contains(&format!(" {n} %")), "{n} at {size:?}: {all}");
            }
            assert!(all.contains("not known"), "{all}");
        }
        // Here the digits are three lines high: each number has its own three lines of signs.
        let all = rows(&mut a, (160, 44));
        let signs = |r: &String| r.matches('%').count();
        assert_eq!(all.iter().map(signs).sum::<usize>(), numbers.len());
        assert!(all.iter().any(|r| r.contains("█▀▀ ▄█")), "61: {all:#?}");
    }
}

/// A limit that starts again after midnight still says at what time, also where only one of the two
/// has room.
#[test]
fn a_limit_that_starts_again_within_a_day_says_the_time() {
    let mut a = scene("accounts-many");
    for size in [(110, 32), (80, 24)] {
        let all = rows(&mut a, size);
        // What is said about the chosen one comes after the fields.
        let fields = all
            .iter()
            .skip(5)
            .take_while(|r| !r.starts_with("Claude 1  "));
        let words = fields.flat_map(|r| r.split_whitespace());
        let times = words.filter(|w| w.len() == 5 && w.as_bytes()[2] == b':');
        // Four of 5 hours, and a week with 22 hours left.
        assert_eq!(times.count(), 5, "{size:?}: {all:#?}");
    }
}

/// What keeps an account from being used, and all else that is known of it, can be read at every
/// size, if only by scrolling.
#[test]
fn all_that_is_said_about_an_account_can_be_reached() {
    let mut all: BTreeMap<_, _> = scenes().into_iter().collect();
    // A limit of a single model has no place in the picture.
    let mut one = example::eight().remove(0);
    let (used, resets_at) = (0.42, None);
    let opus = ("opus".to_string(), Window { used, resets_at });
    one.limits.windows.extend([opus]);
    let mut a = app(View {
        accounts: vec![one],
        ..View::default()
    });
    choose(&mut a, "Accounts");
    all.insert("one-model", a);
    for (name, says) in [
        (
            "accounts-odd",
            vec!["me@home.example", "again in", "1 worker"],
        ),
        ("accounts-full", vec!["Used up until", "me@work.example"]),
        ("accounts-unnamed", vec!["not which limit it is.", "78 %"]),
        ("accounts-out", vec!["Signed out. Enter signs in."]),
        (
            "accounts-paid",
            vec![
                "Paid extra usage is on. Switch it off in its settings; I check again.",
                "hx cannot do that for you.",
                "Nothing asks you first.",
            ],
        ),
        (
            "accounts-add",
            vec!["hx cannot do that for you.", "Nothing asks you first."],
        ),
        ("one-model", vec!["opus: 42 %"]),
    ] {
        let a = all.get_mut(name).unwrap();
        let wheel = |a: &mut App, kind| {
            a.mouse(MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            });
        };
        for size in &SIZES[..SIZES.len() - 1] {
            let mut seen: Vec<String> = Vec::new();
            for _ in 0..12 {
                // Without the keys and the bar at the right, a sentence can be read over its lines.
                let lines = rows(a, *size);
                for line in &lines[..lines.len() - 1] {
                    let line = line.trim_end_matches(['┃', '│', ' ']);
                    let line: Vec<&str> = line.split_whitespace().collect();
                    let line = line.join(" ");
                    if !line.contains(" choose ") && !seen.contains(&line) {
                        seen.push(line);
                    }
                }
                wheel(a, MouseEventKind::ScrollDown);
            }
            (0..12).for_each(|_| wheel(a, MouseEventKind::ScrollUp));
            let seen = seen.join(" ").replace("  ", " ");
            for words in &says {
                let is_there = match *words {
                    "again in" => seen.contains("again at") || seen.contains("starts"),
                    "78 %" => seen.contains("78 %") || seen.contains("unclear which"),
                    words => seen.contains(words),
                };
                assert!(is_there, "{name} at {size:?}: no {words:?} in {seen}");
            }
        }
    }
}

/// A first press chooses, a second one does it, and a box needs only one. The keys at the foot can
/// be pressed too.
#[test]
fn the_accounts_can_be_used_with_the_mouse_alone() {
    let mut v = no_goal(&["claude-1"]);
    v.others = vec![here("codex-1")];
    let mut a = app(v.clone());
    press(&mut a, &[KeyCode::Tab]);
    assert_eq!(click(&mut a, "Accounts"), None);
    click(&mut a, "Accounts");
    assert!(words(&mut a).contains("Which accounts may I use?"));

    // On the name, beside the box, or anywhere else in its column.
    assert_eq!(click_after(&mut a, "[ ] ChatGPT 1", 6), None);
    let said = words(&mut a);
    assert!(said.contains("ChatGPT 1 not selected"), "{said}");
    assert!(said.contains("[ ] ChatGPT 1"), "{said}");
    click_after(&mut a, "[ ] ChatGPT 1", 6);
    assert!(words(&mut a).contains("[x] ChatGPT 1"));
    click(&mut a, "[x] Claude 1");
    let said = words(&mut a);
    assert!(said.contains("[ ] Claude 1"), "{said}");
    assert!(said.contains("Claude 1 not selected"), "{said}");
    click(&mut a, "space select");
    assert!(words(&mut a).contains("[x] Claude 1"));
    assert_eq!(click(&mut a, "enter next"), choice(&[("codex-1", true)]));

    let vendor = ProviderKind::Agy;
    let account = None;
    assert_eq!(click(&mut a, "+ Antigravity"), None);
    let sign_in = Some(Do::SignIn { vendor, account });
    assert_eq!(click(&mut a, "+ Antigravity"), sign_in);
    click(&mut a, "esc back");
    assert!(words(&mut a).contains("What do you want?"));

    // The question about those at work, which stands in front of all the rest.
    let mut h = at_rest();
    h.task("t1", "running", "One.");
    h.session("w8", Some("t1"), "claude-1");
    let mut a = app(h.view());
    click(&mut a, "Accounts");
    click(&mut a, "[x] Claude 1");
    assert!(words(&mut a).contains("Not saved yet"));
    assert_eq!(click(&mut a, "enter save"), None);
    assert_eq!(click(&mut a, "Chat"), None, "it is behind the question");
    assert_eq!(click(&mut a, "Stop them now"), None);
    let boxes = BTreeMap::from([("claude-1".to_string(), false)]);
    let stop = Some(Do::Select { boxes, stop: true });
    assert_eq!(click(&mut a, "Stop them now"), stop);
}

/// Beside the talk one limit on a line, its number in the colour of how much is used.
#[test]
fn the_sidebar_has_a_line_of_dots_for_each_limit() {
    let side = |name: &str, (w, h): (u16, u16)| {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut a = scene(name);
        term.draw(|f| a.draw(f)).unwrap();
        let buf = term.backend().buffer().clone();
        let row = |y| (w - 36..w).map(|x| buf[(x, y)].symbol()).collect();
        let side: Vec<String> = (0..h).map(row).collect();
        let text = side.join(" ");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        (buf, side, text)
    };
    let (buf, all, text) = side("work-many", (140, 42));
    let used = "5 hours Claude 1 ●●●●●●···· 61 % Claude 2 not known ChatGPT 1 ·········· 0 % \
                ChatGPT 2 ●●●●●●●●·· 82 % Antigravity 1 ●●●●●●●●●● 100 % Week Claude 1 \
                ●●········ 20 % Claude 2 ●●●●●····· 53 %";
    assert!(text.contains(used), "{text}");
    let tone = |words: &str| {
        let y = all.iter().position(|r| r.contains(words)).unwrap();
        let x = all[y].split(words).next().unwrap().chars().count();
        buf[(104 + x as u16, y as u16)].fg
    };
    for (words, used) in [("61 %", 0.61), ("82 %", 0.82), ("100 %", 1.0)] {
        assert_eq!(tone(words), heat_ink(used), "{words}");
    }

    let (_, _, text) = side("work-odd", (140, 42));
    let odd = "5 hours or week ChatGPT 1 ●●●●●●●●·· 78 % No numbers ChatGPT 2 signed out";
    assert!(text.contains(odd), "{text}");
    // In a low window only the numbers, one account on a line.
    let (_, _, text) = side("work-eight", (120, 30));
    let low = "Used 5h week Claude 1 61 % 20 % Claude 2 – 53 % ChatGPT 1 0 % 9 %";
    assert!(text.contains(low), "{text}");
}

/// Once stops the keeper, twice goes back, as in other tools of this kind.
#[test]
fn esc_stops_the_keeper_and_twice_goes_back() {
    let mut h = at_rest();
    h.message("n1", "keeper", "Which colour?", None);
    h.message("n2", "owner", "Red.\nBright.", None);
    h.message("n3", "keeper", "Red it is.", None);
    h.session("w2", None, "claude-1");
    let mut a = app(h.view());
    a.paste("and");
    assert!(words(&mut a).contains("esc stop"));
    assert_eq!(esc(&mut a), Some(Do::Interrupt));
    // The second press comes while the first is carried out.
    a.begin(&Do::Interrupt);
    assert_eq!(esc(&mut a), None);
    a.end(None);
    let said = words(&mut a);
    // The talk stays in sight above the list, and the list goes on as the talk does.
    assert!(said.contains("● Red it is. "), "{said}");
    assert!(
        said.contains("Rewind to Do it The goal Red. Bright. "),
        "{said}"
    );
    assert!(said.contains("› (current)"), "{said}");
    // The current one changes nothing.
    press(&mut a, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(a.composer.text(), "and");
    assert!(!words(&mut a).contains("Rewind to"));
    a.now += TimeDelta::seconds(5);
    esc(&mut a);
    esc(&mut a);
    press(&mut a, &[KeyCode::Up; 3]);
    assert!(words(&mut a).contains("› Do it The goal Red. Bright. "));
    press(&mut a, &[KeyCode::Down, KeyCode::Enter]);
    // It is asked once more, and nothing has changed yet.
    let asks = "To the point before you said this: ▎ Red. ▎ Bright. ▎ ";
    let said = words(&mut a);
    assert!(said.contains(asks), "{said}");
    assert!(
        said.contains("› 1. Rewind to this message 2. Never mind"),
        "{said}"
    );
    assert_eq!(a.composer.text(), "and");
    // Never mind, by each of its ways, leads back to the list.
    for never in [
        &[KeyCode::Down, KeyCode::Enter][..],
        &[KeyCode::Char('2')],
        &[KeyCode::Esc],
    ] {
        press(&mut a, never);
        assert!(words(&mut a).contains("› Red. Bright. "));
        press(&mut a, &[KeyCode::Enter]);
    }
    press(&mut a, &[KeyCode::Down, KeyCode::Up, KeyCode::Enter]);
    assert_eq!(a.composer.text(), "Red.\nBright.");
    let said = words(&mut a);
    assert!(said.contains("Which colour?") && !said.contains("Red it is."));
    assert!(said.contains("enter go on from here esc cancel"), "{said}");

    // Esc leaves it all as it was, with what stood in the field.
    assert_eq!(esc(&mut a), None);
    assert_eq!(a.composer.text(), "and");
    assert!(words(&mut a).contains("Red it is."));

    // What did not arrive is still meant for the same place.
    let back = |a: &mut App| {
        a.now += TimeDelta::seconds(5);
        esc(a);
        esc(a);
        press(a, &[KeyCode::Up, KeyCode::Enter, KeyCode::Char('1')]);
        press(a, &[KeyCode::Char('!')]);
    };
    back(&mut a);
    let act = Some(Do::SayInstead("n2".into(), "Red.\nBright.!".into()));
    assert_eq!(enter(&mut a), act);
    a.begin(act.as_ref().unwrap());
    a.end(Some("No answer yet. Try once more.".into()));
    assert_eq!(enter(&mut a), act);
    a.end(None);
    // The draft that stood there is back.
    assert_eq!(a.composer.text(), "and");
    a.composer = Default::default();
    a.paste("More.");
    assert_eq!(enter(&mut a), Some(Do::Say("More.".into())));
    a.end(None);

    // The goal is what the owner said first.
    a.now += TimeDelta::seconds(5);
    esc(&mut a);
    esc(&mut a);
    press(&mut a, &[KeyCode::Up; 4]);
    press(&mut a, &[KeyCode::Enter; 2]);
    assert_eq!(a.composer.text(), "Do it");
    assert!(matches!(enter(&mut a), Some(Do::SayInstead(of, _)) if of == "g1"));
}

/// What happens while a message is on its way.
#[test]
fn going_back_does_not_get_in_the_way_of_a_message() {
    let mut h = at_rest();
    h.message("n1", "owner", "First.", None);
    h.message("n2", "owner", "Second.", None);
    h.session("w2", None, "claude-1");
    let mut a = app(h.view());
    a.paste("Third.");
    let act = enter(&mut a).unwrap();
    a.begin(&act);
    // Esc counts as soon as that is done.
    assert_eq!(esc(&mut a), None);
    assert_eq!(a.waiting(), None);
    press(&mut a, &[KeyCode::Char('x')]);
    assert_eq!(a.composer.text(), "x");
    a.composer = Default::default();
    esc(&mut a);
    esc(&mut a);
    press(&mut a, &[KeyCode::Up; 2]);
    // It arrives below the chosen entry, which stays the chosen one.
    h.message("n3", "owner", "Third.", None);
    a.show(h.view());
    press(&mut a, &[KeyCode::Enter; 2]);
    assert_eq!(a.composer.text(), "First.");
    // When it did not arrive, it waits behind the words that are being changed.
    a.end(Some("No answer yet. Try once more.".into()));
    assert_eq!(a.composer.text(), "First.");
    assert_eq!(a.waiting(), Some(Do::Interrupt));
    assert_eq!(a.waiting(), None);
    esc(&mut a);
    assert_eq!(a.composer.text(), "Third.");
}

#[test]
fn a_long_list_to_go_back_to_keeps_the_chosen_one_in_sight() {
    let mut h = at_rest();
    for i in 0..30 {
        let long = "and so on ".repeat(40);
        h.message(
            &format!("n{i}"),
            "owner",
            &format!("Wish {i}. {long}"),
            None,
        );
    }
    let mut a = app(h.view());
    esc(&mut a);
    esc(&mut a);
    // It has at most 15 lines, also in a high window.
    let all = rows(&mut a, (120, 90));
    let place = |words: &str| all.iter().rposition(|r| r.contains(words)).unwrap();
    assert_eq!(place("› (current)") - place("Rewind to"), 1 + 15);
    for i in (0..30).rev() {
        press(&mut a, &[KeyCode::Up]);
        for size in &SIZES[..SIZES.len() - 1] {
            let all = rows(&mut a, *size).join("\n");
            assert!(all.contains(&format!("› Wish {i}. ")), "{size:?}: {all}");
        }
    }
    press(&mut a, &[KeyCode::Up; 2]);
    // At its end stands the bar that says how far up it is.
    let all = words(&mut a);
    assert!(
        all.contains("› Do it ") && all.contains(" Wish 0. "),
        "{all}"
    );
    // One press chooses, a second one takes it, and a third one says yes.
    assert_eq!(click(&mut a, "Wish 0."), None);
    assert!(a.composer.text().is_empty());
    assert!(words(&mut a).contains("› Wish 0."));
    // The talk above may show it too: the last one on the screen is that of the list.
    let all = rows(&mut a, (80, 24));
    let y = all.iter().rposition(|r| r.contains("› Wish 0.")).unwrap();
    a.mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 8,
        row: y as u16,
        modifiers: KeyModifiers::NONE,
    });
    assert!(words(&mut a).contains("To the point before you said this: ▎ Wish 0."));
    assert_eq!(click(&mut a, "2. Never mind"), None);
    assert!(words(&mut a).contains("› 2. Never mind"));
    click(&mut a, "1. Rewind to this message");
    assert!(a.composer.text().is_empty());
    click(&mut a, "1. Rewind to this message");
    assert!(a.composer.text().starts_with("Wish 0."));
}

#[test]
fn esc_alone_stops_only_a_keeper_that_is_at_work() {
    let mut h = at_rest();
    let mut a = app(h.view());
    assert_eq!(esc(&mut a), None);
    assert!(words(&mut a).contains("Esc once more to rewind."));
    // Two presses far apart are not one, and neither are two with a letter between them.
    a.now += TimeDelta::seconds(3);
    assert_eq!(esc(&mut a), None);
    press(&mut a, &[KeyCode::Char('x')]);
    assert_eq!(esc(&mut a), None);
    assert!(!words(&mut a).contains("Rewind to"));
    // Workers are not stopped by it.
    h.task("t1", "running", "One.");
    h.session("w2", Some("t1"), "claude-1");
    let mut a = app(h.view());
    assert_eq!(esc(&mut a), None);

    // The keeper that was stopped says so, until the owner has written.
    let now = Utc::now();
    let mut h = at_rest();
    h.session("w2", None, "claude-1");
    h.session_ended("w2", "keeper", "claude-1", json!({"end": "interrupted"}));
    let stopped = "I stopped thinking. Tell me how to go on.";
    assert_eq!(sentence(&h.view(), now), stopped);
    h.task("t1", "running", "One.");
    h.session("w3", Some("t1"), "claude-1");
    let waits = "1 worker is on it. The keeper waits for you.";
    assert_eq!(sentence(&h.view(), now), waits);
    let goal = json!({"id": "n1", "who": "owner", "text": "Do more", "instead_of": "g1"});
    h.add("message.said", "owner", goal);
    assert_eq!(sentence(&h.view(), now), "1 worker is on it.");
    assert_eq!(h.view().goal.as_deref(), Some("Do more"));
}

/// Everything that was said stays, the newest first.
#[test]
fn what_was_said_can_be_read_again() {
    let mut h = at_rest();
    h.message("n1", "keeper", "Which of the two?", None);
    h.message("n2", "owner", "The first.", None);
    h.instrument("o1", "bench", "in_use", "Counts.\nMore.");
    h.instrument("o2", "bench", "dropped", "It was wrong.");
    let mut a = app(h.view());
    more(&mut a);
    let said = words(&mut a);
    let mut from = 0;
    for part in [
        "› Do it",
        "● Which of the two?",
        "› The first.",
        "Instrument bench: Counts.",
        "Instrument bench: Not in use any more: It was wrong.",
        "I go on in a moment.",
    ] {
        let at = said[from..].find(part);
        from += at.unwrap_or_else(|| panic!("no {part} after {from} in {said}"));
    }
}

#[test]
fn bad_news_stays_until_a_key_and_good_news_passes() {
    let mut a = app(at_rest().view());
    a.say("Sent.".to_string(), true);
    assert!(words(&mut a).contains("Sent."));
    a.now += TimeDelta::seconds(5);
    assert!(!words(&mut a).contains("Sent."));
    a.say("No answer yet. Try once more.".to_string(), false);
    a.now += TimeDelta::hours(5);
    assert!(words(&mut a).contains("No answer yet. Try once more."));
    press(&mut a, &[KeyCode::Char('x')]);
    assert!(!words(&mut a).contains("No answer yet."));
}

fn git(repo: &Path, args: &[&str]) {
    let mut git = Command::new("/usr/bin/git");
    git.arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"]);
    git.env("GIT_CONFIG_GLOBAL", "/dev/null");
    let out = git.args(args).output().unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn the_start_is_named_with_what_is_not_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let shop = dir.path().join("shop");
    std::fs::create_dir(&shop).unwrap();
    let none = "In shop. No commit here, so I start from the files as they are.";
    assert_eq!(start_line(&shop), none);
    git(&shop, &["init", "-q"]);
    assert_eq!(start_line(&shop), none);

    std::fs::write(shop.join("app.py"), "a\nb\nc\n").unwrap();
    git(&shop, &["add", "-A"]);
    git(&shop, &["commit", "-q", "-m", "x"]);
    let clean = start_line(&shop);
    assert!(
        clean.starts_with("In shop, from the last commit ("),
        "{clean}"
    );
    assert_eq!(
        clean.len(),
        "In shop, from the last commit (a1b2c3d).".len()
    );

    std::fs::write(shop.join("é.py"), "").unwrap();
    let one = start_line(&shop);
    assert!(one.ends_with("). Not in it: é.py."), "{one}");
    for name in ["a", "b", "c"] {
        std::fs::write(shop.join(name), "").unwrap();
    }
    let before = files(&shop);
    let many = start_line(&shop);
    let more = "). Not in it: a, b, c, ....";
    assert!(many.ends_with(more), "{many}");
    assert_eq!(files(&shop), before, "the owner's folder is only read");

    // What the repository ignores is not in its commit: the work would start from the files.
    std::fs::write(shop.join(".gitignore"), "own/\n").unwrap();
    std::fs::create_dir(shop.join("own")).unwrap();
    let own = start_line(&shop.join("own"));
    assert!(own.starts_with("In own. No commit here"), "{own}");
}

#[test]
fn what_the_keeper_does_stands_in_the_talk() {
    let mut h = at_rest();
    h.session("w2", None, "claude-1");
    let run = does("1", "Bash", json!({"command": "make all"}));
    let read = |id: &str, path: &str| does(id, "Read", json!({"file_path": path}));
    let output = "one\ntwo\nthree\nfour\nfive\nsix";
    let mut lines = vec![says("a", "I build it.", 1_500, 0), run];
    h.stream("w2", &lines);
    let mut a = app(h.view());
    more(&mut a);
    let said = words(&mut a);
    assert!(said.contains("● I build it. ● Running make all"), "{said}");
    assert!(said.contains(", 1.5k tokens"), "{said}");

    // It is read as it grows, and what was read one after the other is one step.
    lines.extend([
        did("1", output, false, json!(null)),
        read("2", "/a/one.rs"),
        did("2", "", false, json!(null)),
        read("3", "/a/two.rs"),
    ]);
    h.stream("w2", &lines);
    a.look();
    let said = words(&mut a);
    let ran = "● Ran make all ⎿ one two three … 3 more lines (ctrl+o) ● Reading /a/two.rs";
    assert!(said.contains(ran), "{said}");
    let ctrl_o = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL);
    a.key(ctrl_o);
    assert!(words(&mut a).contains("one two three four five six ●"));
    // Then only the talk, and the steps again.
    a.key(ctrl_o);
    assert!(!words(&mut a).contains("Ran make all"));
    a.key(ctrl_o);

    // What it told the owner stands where it said it, and not as a command.
    let tell = json!({"command": "./ask say \"Half of it is there.\""});
    lines.extend([
        did("3", "", false, json!(null)),
        does("4", "Bash", tell),
        did("4", "", false, json!(null)),
        does("5", "Bash", json!({"command": "false"})),
        did("5", "It broke.", true, json!(null)),
        does(
            "6",
            "Write",
            json!({"file_path": "/a/three.rs", "content": "x\ny\n"}),
        ),
    ]);
    h.stream("w2", &lines);
    h.message("n1", "keeper", "Half of it is there.", None);
    h.session_ended("w2", "keeper", "claude-1", json!({"end": "interrupted"}));
    a.show(h.view());
    a.look();
    let said = words(&mut a);
    let after = "⎿ /a/one.rs, /a/two.rs ● Half of it is there. ● Ran false ⎿ It \
        broke. ● Wrote /a/three.rs 2 lines ⎿ Cut off. Claude 1 worked for 0s, 1.5k tokens. You \
        stopped it.";
    assert!(said.contains(after), "{said}");
    assert!(!said.contains("ask say"), "{said}");
}

/// The owner reads what was said to them. All that was done in between is one line.
#[test]
fn what_was_done_between_two_messages_is_one_line() {
    let mut h = at_rest();
    let run = |id: &str, line: &str| does(id, "Bash", json!({"command": line}));
    let edit = |id: &str| {
        let what = json!({"file_path": "/a/b.rs", "old_string": "x", "new_string": "y"});
        does(id, "Edit", what)
    };
    h.session("w2", None, "claude-1");
    let mut lines = vec![
        says("a", "I look around.", 1_500, 0),
        run("1", "./ask look"),
        did("1", "a\nb\nc", false, json!(null)),
        run("2", "./ask task \"One.\""),
        did("2", "t1", false, json!(null)),
        edit("3"),
        did("3", "", false, json!(null)),
        edit("4"),
        did("4", "", false, json!(null)),
        run("5", "./ask say \"One is on it.\""),
        did("5", "", false, json!(null)),
        run("6", "make all"),
    ];
    h.stream("w2", &lines);
    h.message("n1", "keeper", "**One** is on it.", None);
    let mut a = app(h.view());
    let said = words(&mut a);
    let talk = "› Do it ● Worked for 0s, 2 commands, 1 file changed ● One is on it. ● At work: 1 command ⎿ \
        Running make all";
    assert!(said.contains(talk), "{said}");

    // Its last words to nobody are folded too, and so are the sessions after it that only spoke
    // with the workers. How the last one ended is said.
    lines.push(did("6", "", false, json!(null)));
    lines.push(says("b", "I wait for t1.", 500, 0));
    h.stream("w2", &lines);
    let why = |why: &str, end: &str| json!({"why": why, "end": end});
    h.session_ended(
        "w2",
        "keeper",
        "claude-1",
        why("the owner said something", "ended"),
    );
    h.session("w3", None, "claude-1");
    h.stream("w3", &[says("c", "t1 is done, I go on.", 1_000, 0)]);
    h.session_ended("w3", "keeper", "claude-1", why("t1 is done", "limit"));
    let done = "● One is on it. ● Worked for 0s, 3.0k tokens, 1 command ⎿ The account is used up.";
    let said = words(&mut app(h.view()));
    assert!(said.contains(done), "{said}");

    // The owner asked, before it or while it was at work, and it answered without `./ask say`.
    h.message("n2", "owner", "And now?", None);
    h.session("w4", None, "claude-1");
    h.stream(
        "w4",
        &[run("1", "./ask look"), says("d", "All is well.", 1_000, 0)],
    );
    let asked = why("t2 is done; the owner said something", "ended");
    h.session_ended("w4", "keeper", "claude-1", asked);
    let mut a = app(h.view());
    let said = words(&mut a);
    let answer = "› And now? ● 1 command ● All is well. ● Worked for 0s, 1.0k tokens";
    assert!(said.contains(answer), "{said}");
    h.session("w5", None, "claude-1");
    h.message("n3", "owner", "Sure?", None);
    h.stream("w5", &[says("e", "Quite sure.", 1_000, 0)]);
    h.session_ended("w5", "keeper", "claude-1", why("t3 is done", "ended"));
    assert!(words(&mut app(h.view())).contains("● Quite sure."));
    more(&mut a);
    let said = words(&mut a);
    assert!(
        said.contains("● Ran ./ask look") && said.contains("● All is well."),
        "{said}"
    );
}

#[test]
fn what_the_owner_took_back_is_gone() {
    let mut h = at_rest();
    h.message("n1", "owner", "Red.", None);
    h.session("w2", None, "claude-1");
    h.stream("w2", &[says("a", "I paint it red.", 10, 0)]);
    h.session_ended("w2", "keeper", "claude-1", json!({}));
    let said = words(&mut app(h.view()));
    assert!(said.contains("› Red. ● I paint it red."), "{said}");
    let instead = json!({"id": "n2", "who": "owner", "text": "Blue.", "instead_of": "n1"});
    h.add("message.said", "owner", instead);
    let said = words(&mut app(h.view()));
    assert!(
        said.contains("› Blue.") && !said.to_lowercase().contains("red"),
        "{said}"
    );
}

#[test]
fn the_mouse_opens_scrolls_and_copies() {
    let mut h = at_rest();
    h.task("t1", "running", "Begin.");
    h.session("w2", Some("t1"), "codex-1");
    h.message("n1", "keeper", "Which of the two?", None);
    let mut a = app(h.view());
    assert_eq!(click(&mut a, "Which"), None, "a click copies nothing");
    let all = rows(&mut a, (80, 24));
    let y = all.iter().position(|r| r.contains("Which of")).unwrap() as u16;
    let x = all[y as usize].chars().position(|c| c == 'W').unwrap() as u16;
    let mut mouse = |kind, column| {
        let modifiers = KeyModifiers::NONE;
        a.mouse(MouseEvent {
            kind,
            column,
            row: y,
            modifiers,
        })
    };
    mouse(MouseEventKind::Down(MouseButton::Left), x + 7);
    mouse(MouseEventKind::Drag(MouseButton::Left), x);
    let copied = mouse(MouseEventKind::Up(MouseButton::Left), x);
    assert_eq!(copied, Some(Do::Copy("Which of".into())));
    assert_eq!(click(&mut a, "Workers"), None);
    let said = words(&mut a);
    assert!(
        said.contains("● t1 Begin. ChatGPT 1") && said.contains("› Begin."),
        "{said}"
    );
    press(&mut a, &[KeyCode::Esc]);
    assert!(words(&mut a).contains("● Which of the two?"));
}

/// The owner writes while the keeper works, and takes it back.
#[test]
fn a_step_stands_after_what_was_there_before_it() {
    let mut h = at_rest();
    h.session("w2", None, "claude-1");
    let mut lines = vec![says("a", "I begin.", 10, 0)];
    h.stream("w2", &lines);
    let mut a = app(h.view());
    more(&mut a);
    let later = |a: &mut App, h: &Home| {
        a.show(h.view());
        a.now = Utc::now();
        a.look();
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    // The records count in milliseconds.
    later(&mut a, &h);
    h.message("n1", "owner", "Make it red.", None);
    later(&mut a, &h);
    // A command beside the words for the owner is shown.
    let both = "./ask say \"Red it is.\" && paint red";
    lines.push(does("1", "Bash", json!({"command": both})));
    lines.push(did("1", "", false, json!(null)));
    h.message("n2", "keeper", "Red it is.", None);
    h.stream("w2", &lines);
    later(&mut a, &h);
    let said = words(&mut a);
    let order =
        "● I begin. › Make it red. ● Ran ./ask say \"Red it is.\" && paint red ● Red it is.";
    assert!(said.contains(order), "{said}");

    h.session_ended("w2", "keeper", "claude-1", json!({"end": "interrupted"}));
    let instead = json!({"id": "n3", "who": "owner", "text": "Blue.", "instead_of": "n1"});
    h.add("message.said", "owner", instead);
    later(&mut a, &h);
    let said = words(&mut a);
    assert!(said.contains("● I begin. › Blue."), "{said}");
    assert!(!said.to_lowercase().contains("red"), "{said}");
    // A window that did not see it happen shows nothing that may be taken back.
    let said = words(&mut app(h.view()));
    assert!(
        said.contains("› Do it") && said.contains("› Blue."),
        "{said}"
    );
    assert!(!said.to_lowercase().contains("red"), "{said}");
}

/// The ways in which a keeper tells something are many, and some are not known.
#[test]
fn words_stand_where_they_were_said() {
    let mut h = at_rest();
    h.session("w2", None, "claude-1");
    let run = |id: &str, line: &str| does(id, "Bash", json!({"command": line}));
    let lines = [
        run("1", "./ask say \"It's one.\" && false"),
        did("1", "no", true, json!(null)),
        run("2", "python3 tell.py"),
        did("2", "", false, json!(null)),
        run("3", "cd project; ../ask say 'Three.'"),
        did("3", "", false, json!(null)),
        run("4", "./ask say \"Never told.\" && true"),
        did("4", "no goal", true, json!(null)),
        run("5", "true five"),
        did("5", "", false, json!(null)),
        run("6", "./ask say \"$(cat six)\""),
        did("6", "", false, json!(null)),
        run("7", "true seven"),
        did("7", "", false, json!(null)),
    ];
    h.stream("w2", &lines);
    for (id, text) in [
        ("n1", "It's one."),
        ("n2", "Two."),
        ("n3", "Three."),
        ("n6", "Six."),
    ] {
        h.message(id, "keeper", text, None);
    }
    let mut a = app(h.view());
    more(&mut a);
    let said = rows(&mut a, (100, 80)).join(" ");
    let mut from = 0;
    let order = [
        "● It's one.",
        "tell.py",
        "● Two.",
        "../ask say",
        "● Three.",
        "Never told",
        "true five",
        "● Six.",
        "true seven",
    ];
    for part in order {
        let at = said[from..].find(part);
        from += at.unwrap_or_else(|| panic!("{part} is not in its place: {said}"));
    }
}

/// The window was away while one keeper ended and the next began.
#[test]
fn what_is_read_late_does_not_stand_last() {
    let mut h = at_rest();
    h.session("w2", None, "claude-1");
    h.stream("w2", &[says("a", "I begin.", 10, 0)]);
    let mut a = app(h.view());
    more(&mut a);
    let wait = || std::thread::sleep(std::time::Duration::from_millis(5));
    let both = [says("a", "I begin.", 10, 0), says("b", "Old work.", 10, 0)];
    h.stream("w2", &both);
    h.session_ended("w2", "keeper", "claude-1", json!({"end": "ended"}));
    wait();
    h.session("w3", None, "claude-1");
    h.stream("w3", &[says("c", "New work.", 10, 0)]);
    wait();
    a.show(h.view());
    a.now = Utc::now();
    a.look();
    let said = words(&mut a);
    let place = |part: &str| said.find(part).unwrap_or_else(|| panic!("{part}: {said}"));
    assert!(place("I begin.") < place("Old work."), "{said}");
    assert!(place("Old work.") < place("New work."), "{said}");
}

#[test]
fn a_change_that_failed_is_said_to_have_failed() {
    let mut h = at_rest();
    h.session("w2", None, "claude-1");
    let edit = json!({"file_path": "/a/b.rs", "old_string": "x", "new_string": "y"});
    let lines = [
        does("1", "Edit", edit),
        did("1", "not found", true, json!(null)),
        does("2", "Read", json!({"file_path": "/a/c.rs"})),
        did("2", "no such file", true, json!(null)),
        says("b", "Hm.\n```\nname     passed\nbench    41\n```", 1, 0),
    ];
    h.stream("w2", &lines);
    let mut a = app(h.view());
    more(&mut a);
    let said = words(&mut a);
    let failed = "● Edited /a/b.rs ⎿ It failed. ● Read /a/c.rs ⎿ It failed. ● Hm.";
    assert!(said.contains(failed), "{said}");
    let columns = rows(&mut a, (80, 24)).join("\n");
    assert!(columns.contains("name     passed"), "{columns}");
}

#[test]
fn all_of_a_step_opens_where_it_stands() {
    let mut h = at_rest();
    h.session("w2", None, "claude-1");
    let mut lines = Vec::new();
    for i in 0..30 {
        let id = i.to_string();
        lines.push(does(&id, "Bash", json!({"command": format!("run {i}.")})));
        let output: Vec<String> = (0..20).map(|n| format!("{i}-{n}")).collect();
        lines.push(did(&id, &output.join("\n"), false, json!(null)));
    }
    h.stream("w2", &lines);
    let mut a = app(h.view());
    more(&mut a);
    let ctrl_o = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL);
    words(&mut a);
    press(&mut a, &[KeyCode::PageUp; 5]);
    let before = words(&mut a);
    let first = before.split("Ran run ").nth(1).unwrap();
    let first = format!("Ran run {}", first.split_whitespace().next().unwrap());
    a.key(ctrl_o);
    let after = words(&mut a);
    assert!(
        after.contains(&first) && !after.contains("more lines"),
        "{first}: {after}"
    );
    // Folded, all of it is one line, and that opens at its beginning.
    a.key(ctrl_o);
    assert!(words(&mut a).contains("● At work: 30 commands"));
    // From the middle of a long one, where none begins, the steps of a worker fold.
    h.task("t1", "running", "Begin.");
    h.session("w3", Some("t1"), "claude-1");
    h.stream("w3", &lines);
    a.show(h.view());
    click(&mut a, "Workers");
    a.look();
    a.key(ctrl_o);
    words(&mut a);
    press(&mut a, &[KeyCode::PageUp]);
    let rows_before = rows(&mut a, (100, 12)).join(" ");
    let inside = rows_before.split_whitespace().find_map(|w| {
        let (step, line) = w.split_once('-')?;
        line.parse::<u32>().ok()?;
        step.parse::<u32>().ok()
    });
    a.key(ctrl_o);
    let after = rows(&mut a, (100, 12)).join(" ");
    let step = inside.expect("a line of an output");
    let near = (step..=step + 1).any(|n| after.contains(&format!("Ran run {n}.")));
    assert!(near, "{step}: {rows_before} / {after}");
    // End leads to the end, as the sign says.
    press(&mut a, &[KeyCode::Esc]);
    words(&mut a);
    press(&mut a, &[KeyCode::PageUp]);
    more(&mut a);
    words(&mut a);
    press(&mut a, &[KeyCode::PageUp]);
    assert!(words(&mut a).contains("below, end"));
    press(&mut a, &[KeyCode::End]);
    assert!(words(&mut a).contains("Ran run 29."));
}

#[test]
fn nothing_is_lost_on_the_way_between_the_parts() {
    let mut h = at_rest();
    h.task("t1", "running", "Begin.");
    h.session("w2", Some("t1"), "codex-1");
    h.page("o1");
    // What is typed or pasted elsewhere goes to the keeper.
    let mut a = app(h.view());
    click(&mut a, "Workers");
    press(&mut a, &[KeyCode::Char('h'), KeyCode::Char('i')]);
    click(&mut a, "Settings");
    a.paste(" you");
    assert_eq!(a.composer.text(), "hi you");
    assert!(words(&mut a).contains("› Do it"));
    // Boxes wait, and it is said that they do not count yet.
    click(&mut a, "Accounts");
    press(&mut a, &[SPACE, KeyCode::Tab, KeyCode::BackTab]);
    let said = words(&mut a);
    assert!(said.contains("[ ] Claude 1"), "{said}");
    click(&mut a, "Chat");
    assert!(words(&mut a).contains("The accounts are not saved yet."));

    // While a message is on its way Stop waits, and the settings stay open.
    let act = enter(&mut a).unwrap();
    a.begin(&act);
    click(&mut a, "Settings");
    assert_eq!(click(&mut a, "Stop"), None);
    assert_eq!(click(&mut a, "Stop"), None);
    assert!(words(&mut a).contains("Open the dashboard"));
    // To look around does not wait.
    press(&mut a, &[KeyCode::Esc]);
    assert!(words(&mut a).contains("› Do it"));
    a.end(None);

    // A keeper that is not saved is not dropped without a word.
    choose(&mut a, "Keeper");
    press(&mut a, &[KeyCode::Right]);
    click(&mut a, "Chat");
    assert!(words(&mut a).contains("The keeper was not changed."));

    // The goal ends while another part is in front: the field is ready for the next.
    click(&mut a, "Workers");
    a.show(no_goal(&["claude-1"]));
    assert!(words(&mut a).contains("What do you want?"));
    let mouse = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 10,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    a.mouse(mouse);
    press(&mut a, &[KeyCode::Char('x')]);
    assert_eq!(a.composer.text(), "x");
}

#[test]
fn a_task_that_never_began_and_a_dashboard_that_is_down_say_why() {
    let mut h = at_rest();
    let task = json!({"id": "t1", "state": "stopped", "text": "Begin.", "from": "t0",
        "why": "Not needed."});
    h.add("task.changed", "runner", task);
    h.page("o1");
    let mut v = h.view();
    let trouble = "Another program uses the address of the page, http://localhost:4711.";
    v.page_trouble = Some(trouble.to_string());
    let mut a = app(v);
    let said = words(&mut a);
    assert!(said.contains("1 instrument set, 1 task stopped"), "{said}");
    more(&mut a);
    assert!(words(&mut a).contains("● Task t1 stopped ⎿ Not needed."));
    assert!(words(&mut a).contains("Claude 1 61 %"), "without a sidebar");
    click(&mut a, "Workers");
    assert!(words(&mut a).contains("Stopped before it began. Not needed."));
    click(&mut a, "Settings");
    assert!(words(&mut a).contains(trouble));
    let narrow = rows(&mut a, (72, 24));
    assert!(narrow[0].contains("Dashboard"), "{}", narrow[0]);
}

/// One plain line where another model answered, and nothing elsewhere.
#[test]
fn another_model_is_said_where_it_answered() {
    let mut h = at_rest();
    h.task("t1", "running", "Write it.");
    let session = |id: &str, more: serde_json::Value| {
        let mut data = json!({"id": id, "role": "worker", "task": "t1", "account": "claude-1",
            "tool_version": "1", "state": "started"});
        for (field, value) in more.as_object().unwrap() {
            data[field] = value.clone();
        }
        data
    };
    let words_of = "big-4-8 answered in place of big-5-6.";
    let init = json!({"type": "system", "subtype": "init", "model": "big-5-6"});
    let other = json!({"type": "system", "subtype": "model_refusal_fallback",
        "original_model": "big-5-6", "fallback_model": "big-4-8"});
    let seen = |h: &Home| {
        let mut a = app(h.view());
        let talk = words(&mut a);
        click(&mut a, "Workers");
        (talk, words(&mut a))
    };

    // An hx from before gave no effort, and none is shown.
    h.add(
        "session.changed",
        "runner",
        session("w2", json!({"model": "big"})),
    );
    h.session("w3", None, "claude-1");
    for id in ["w2", "w3"] {
        h.stream(id, &[init.clone(), says("a", "I begin.", 10, 0)]);
    }
    let (talk, workers) = seen(&h);
    assert!(
        workers.contains("Claude 1 big ") && !workers.contains("high"),
        "{workers}"
    );
    assert!(!talk.contains("in place of") && !workers.contains("in place of"));

    // While they are at work, their streams say it.
    h.stream("w2", &[init.clone(), other.clone()]);
    let (talk, workers) = seen(&h);
    assert!(workers.contains(words_of), "{workers}");
    assert!(!talk.contains("in place of"), "{talk}");
    h.stream("w3", &[init, other, says("a", "I go on.", 10, 0)]);
    let (talk, _) = seen(&h);
    assert_eq!(talk.matches(words_of).count(), 1, "{talk}");
    let line = format!("● At work ⎿ {words_of} I go on.");
    assert!(talk.contains(&line), "{talk}");
    // Also when it never began with the one that was named.
    let named = session("w2", json!({"model": "big-5-6"}));
    h.add("session.changed", "runner", named);
    h.stream(
        "w2",
        &[json!({"type": "system", "subtype": "init", "model": "big-4-8"})],
    );
    let (_, workers) = seen(&h);
    assert!(workers.contains(words_of), "{workers}");

    // Later it is on record.
    h.stream("w2", &[]);
    let on_record = json!({"model": "big", "effort": "high", "is_usual_effort": true,
        "answered": "big-4-8", "in_place_of": "big-5-6"});
    h.add("session.changed", "runner", session("w2", on_record));
    let (_, workers) = seen(&h);
    assert!(workers.contains("Claude 1 big high"), "{workers}");
    assert!(workers.contains(words_of), "{workers}");

    // One keeper after the other had another model: still one line, and it is said once.
    for id in ["w3", "w4", "w5"] {
        let on_record =
            json!({"why": "t1 is done", "answered": "big-4-8", "in_place_of": "big-5-6"});
        h.session(id, None, "claude-1");
        h.stream(id, &[says("a", "I go on.", 10, 0)]);
        h.session_ended(id, "keeper", "claude-1", on_record);
    }
    let (talk, _) = seen(&h);
    assert_eq!(talk.matches(words_of).count(), 1, "{talk}");
    assert_eq!(talk.matches("● Worked for").count(), 1, "{talk}");
}
