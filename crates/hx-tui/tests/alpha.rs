//! The window of `hx`: which screen is shown, what it says, what Enter agrees to, and that
//! looking writes nothing. The records are made up by the example, so both draw the same scenes.

#[allow(dead_code)]
#[path = "../examples/alpha.rs"]
mod example;

use std::collections::BTreeMap;
use std::mem::take;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{Local, TimeDelta, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use example::{
    account, app, changes, closed, cut_off, did, does, here, models, more, names, press, says,
    scenes, stopped_early, Home,
};
use hx_adapters::accounts::{
    note_billing, Account, Closed, Removal, Window, BILLED, FAILED_LAST, FIVE_HOURS, STOPPED_EARLY,
    WEEK,
};
use hx_adapters::activity::Changed;
use hx_adapters::stream::Billing;
use hx_adapters::ProviderKind;
use hx_bench::ask::clock;
use hx_bench::control::{send_owner_command, OwnerCommand, OwnerDecision};
use hx_bench::goal::{open_goal, Opened};
use hx_bench::images::{Image, Images, IMAGE_MAX_BYTES};
use hx_bench::notices;
use hx_bench::versions::Changes;
use hx_core::keeper::{SessionEnd, SessionState, Status, GOAL};
use hx_tui::alpha::data::{files_of, papers, read_goal, start_line, View, MOST_FILES};
use hx_tui::alpha::screens::{screen_of, sentence, Screen};
use hx_tui::alpha::{App, Between, Do};
use hx_tui::theme::{heat_ink, FAINT, IN, INK, OUT, RAISED, STOP};
use hx_tui::{is_clean, Copied, Depth};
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
    // The light under the tab in front is no word.
    let words = words.filter(|w| w.contains(|c| c != '▀'));
    words.collect::<Vec<_>>().join(" ")
}

/// The words of a page without its signs: the marks, the switches, the edges and the bars.
fn page(app: &mut App, size: (u16, u16)) -> String {
    let all = rows(app, size).join(" ");
    let all = all.replace(['·', '●', '•', '█', '┃', '▀', '▄'], " ");
    let is_edge = |c| ('─'..='╿').contains(&c);
    let all = all.replace(is_edge, " ");
    all.split_whitespace().collect::<Vec<_>>().join(" ")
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

/// Presses and releases the mouse on these words.
fn click(app: &mut App, words: &str) -> Option<Do> {
    click_after(app, words, 0)
}

/// The same, so many cells after the first of them.
fn click_after(app: &mut App, words: &str, cells: usize) -> Option<Do> {
    let all = rows(app, (80, 24));
    let (x, y) = place_of(&all, words);
    click_at(app, (x + cells, y))
}

/// Where these words stand first.
fn place_of(all: &[String], words: &str) -> (usize, usize) {
    let place = |(y, r): (usize, &String)| Some((r[..r.find(words)?].chars().count(), y));
    let place = all.iter().enumerate().find_map(place);
    place.unwrap_or_else(|| panic!("no {words} in {all:#?}"))
}

/// The same at a cell of the last frame.
fn click_at(app: &mut App, (x, y): (usize, usize)) -> Option<Do> {
    let mut mouse = |kind| {
        app.mouse(MouseEvent {
            kind,
            column: x as u16,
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
        if item == "Accounts" {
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

/// What stands in the chat before the owner has said anything.
const FIRST_WORDS: &str = "Tell me what you want to do. We work it out together, and /start begins";

/// The page that asks which accounts hx may use, where these are found.
fn asked(view: View) -> App {
    let mut a = app(View::default());
    a.show(view);
    a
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
    assert_eq!(screen_of(&no_goal(&["claude-1"])), Screen::Start);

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
fn an_account_that_was_billed_is_not_said_to_have_cost_nothing() {
    let now = Utc::now();
    let mut h = Home::new("Make a small thing");
    h.task("t1", "open", "It.");
    let mut v = h.view();
    let mut a = stopped_early("claude-1");
    let resets_at = now + TimeDelta::minutes(130);
    let line = serde_json::json!({"type": "rate_limit_event", "rate_limit_info": {
        "status": "rejected", "rateLimitType": "five_hour", "utilization": 1.0,
        "isUsingOverage": true, "resetsAt": resets_at.timestamp()}});
    let said = Billing::of(ProviderKind::Claude, &line, now).unwrap();
    note_billing(&mut a, "", &said, now);
    v.accounts = vec![a.clone()];
    let says = sentence(&v, now);
    assert!(says.starts_with("Claude 1 was billed beyond the plan, so I stopped it until "));

    // Nor is it on the page, or where only more was used than hx wanted.
    let mut unsaid = a.clone();
    unsaid.limits.closed.clear();
    for a in [a, unsaid] {
        v.accounts = vec![a];
        let mut app = app(v.clone());
        choose(&mut app, "Accounts");
        let said = words(&mut app);
        assert!(said.contains("Claude 1: Stopped until "), "{said}");
        assert!(said.contains(": paid usage is on."), "{said}");
        assert!(!said.contains("nothing is billed"), "{said}");
    }
}

/// Its time to be asked again has passed, and nobody has asked.
#[test]
fn an_account_without_a_number_is_not_said_to_stop_at_10_percent() {
    let mut h = Home::new("Make a small thing");
    h.task("t1", "open", "It.");
    let mut v = h.view();
    let mut a = example::paid(account("codex-1", None));
    a.limits.read_at = Some(Utc::now() - TimeDelta::minutes(11));
    v.accounts = vec![a];
    let mut app = app(v);
    choose(&mut app, "Accounts");
    let said = words(&mut app);
    assert!(
        said.contains("what is left is unknown. I ask before I use it."),
        "{said}"
    );
    assert!(!said.contains("top at 10 % left"), "{said}");
}

#[test]
fn the_first_row_that_applies_is_said() {
    let now = Utc::now();
    let mut h = Home::new("Do it");
    h.task("t1", "running", "Begin.");
    h.call("c1", None, None, "");
    h.message("n1", "keeper", "I would take this one.", Some("t1.1"));
    h.session("w1", Some("t1"), "claude-1");
    let mut v = h.view();
    v.accounts = vec![account("claude-1", None), stopped_early("codex-1")];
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
    let mut none_on = v.clone();
    none_on.others = take(&mut none_on.accounts);
    let says = "No account is on. Turn one on, or add one, under Accounts.";
    assert_eq!(sentence(&none_on, now), says);
    let resets_at = v.accounts[0].limits.windows[FIVE_HOURS].resets_at.unwrap();
    let stopped = format!(
        "ChatGPT 1 stopped at 10 % left until {}, so that nothing is billed. I go on then.",
        clock(resets_at, now)
    );
    assert_eq!(sentence(&v, now), stopped);
    let limits = &mut v.accounts[0].limits;
    (limits.used, limits.windows) = (None, BTreeMap::new());
    let unknown =
        "Paid usage is on for ChatGPT 1, and it does not say how much is left. I ask again at ";
    // It may give no number then either.
    let asks_at = v.accounts[0].limits.read_at.unwrap() + TimeDelta::minutes(10);
    let unknown = format!("{unknown}{}.", clock(asks_at, now));
    assert_eq!(sentence(&v, now), unknown);
    v.accounts[0].limits.is_paid = false;
    let (until, why) = (now + TimeDelta::minutes(30), BILLED.to_string());
    let shut = Closed { until, why };
    v.accounts[0].limits.closed.insert(String::new(), shut);
    let billed = "ChatGPT 1 was billed beyond the plan, so I stopped it until ";
    assert!(sentence(&v, now).starts_with(billed));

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
    v.accounts = vec![out, stopped_early("codex-1"), account("agy-1", None)];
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
    // One whose removal did not come to its end cannot be turned on.
    let mut going = with(v.clone(), "claude-2");
    let mut one = account("claude-2", None);
    (one.selected, one.signed_in, one.removal) = (false, false, Some(Removal::Begun));
    going.others = vec![one];
    assert_eq!(sentence(&going, now), gone);
    let mut not_on = with(v.clone(), "codex");
    not_on.others = vec![not_on.accounts.remove(1)];
    let says = "ChatGPT is off. Turn it on under Accounts, or tell me how to go on.";
    assert_eq!(sentence(&not_on, now), says);

    // One that stopped before it is billed comes back by itself.
    let mut costs = with(v.clone(), "codex");
    costs.accounts[1] = stopped_early("codex-1");
    assert!(sentence(&costs, now).starts_with("I go on at "));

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
    assert_eq!(line_after(&h, "ChatGPT 1"), "Claude 1 5h 39 % left");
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
        let pages = ["accounts", "result", "draft-whole"];
        let is_page = pages.iter().any(|page| name.starts_with(page));
        let text = match is_page {
            true => page(&mut app, (80, 24)),
            false => words(&mut app),
        };
        said.insert(name, text);
    }
    for (scene, text) in [
        ("accounts-none", "Which accounts may I use? "),
        (
            "accounts-none",
            "Claude ChatGPT Antigravity enter sign in Agents have full access to this computer. hx does not see your password. You \
             can add several, one for work and one of your own. arrows choose enter opens its \
             sign-in tab menu",
        ),
        ("accounts-looking", "Looking for accounts on this computer "),
        (
            "accounts-first",
            "Which accounts may I use? Claude 1 off ChatGPT 1 off signed in without hx",
        ),
        ("accounts-first", "+ Add an account a"),
        (
            "accounts-first",
            "space turn on x can't remove r rename a add tab menu",
        ),
        (
            "accounts-first",
            "Can be turned off, not removed. Agents have full access to this computer.",
        ),
        ("accounts", "Claude 1 on ChatGPT 1 paused"),
        ("accounts", "ChatGPT 1 paused "),
        ("accounts", "39 % left Signed out"),
        (
            "accounts",
            "enter sign in space turn off x remove r rename a add",
        ),
        (
            "accounts-asked",
            "arrows choose space turn off x remove r rename a add esc back",
        ),
        (
            "accounts-odd",
            "Claude 1 on Claude 2 on ChatGPT 1 on 5 hours 39 % left 5 hours 0 % left 5h \
             or week 22 % left",
        ),
        ("accounts-odd", " Used up until "),
        ("accounts-odd", "Week 80 % left Week 67 % left"),
        (
            "accounts-odd",
            "ChatGPT 2 paused Antigravity 1 off Antigravity 2 off Signed out 5 hours not known yet 5 \
             hours not known yet Sign in to use it.",
        ),
        (
            "accounts-odd",
            "Antigravity 3 Not removed yet + Add an account a x tries again.",
        ),
        ("accounts-odd", "Claude 1: 5 hours resets in 2h "),
        (
            "accounts-odd",
            "Week resets in 3 days. me@home.example. 1 worker at work.",
        ),
        ("accounts-many", "1 worker at work"),
        (
            "accounts-many",
            "space turn off, asks first x remove r rename a add esc back",
        ),
        ("accounts-many", "18 % left"),
        ("accounts-many", "no limit"),
        ("accounts-full", "me@work.example."),
        ("accounts-unnamed", "It is not known which limit that is. "),
        ("accounts-out", "Signed out 5 hours"),
        // With the time where it has room: after ten in the evening it is that of tomorrow.
        ("accounts-paid", "1 worker at work Stopped"),
        ("accounts-paid", "Claude 1: Paid usage is on. I stop at 10 % left."),
        ("accounts-stopped", "Claude 2: Stopped at 10 % left until "),
        (
            "accounts-no-number",
            "ChatGPT 1: Paid usage is on and what is left is unknown. I ask at ",
        ),
        (
            "accounts-out",
            "enter sign in space turn off x remove r rename a add esc back",
        ),
        (
            "accounts-here",
            "me@home.example, signed in without hx. Can be turned off, not removed.",
        ),
        (
            "accounts-going",
            "arrows choose x tries again a add esc back",
        ),
        (
            "accounts-add",
            "Agents have full access to this computer.",
        ),
        ("accounts-add", "Add an account "),
        (
            "accounts-add",
            "arrows choose enter opens its sign-in esc back",
        ),
        ("accounts-adding", "5 hours checking…"),
        ("accounts-remove", "Remove Claude 2?"),
        (
            "accounts-remove",
            "arrows choose enter do it esc change nothing",
        ),
        ("accounts-turn-off", "Turn Claude 1 off?"),
        ("accounts-adding", "1 worker finishing"),
        (
            "keeper",
            "Account ‹ Any account › Model The usual one Effort The usual one While it",
        ),
        (
            "keeper-set",
            "Account Claude Model ‹ Big 5 › Effort The usual one",
        ),
        ("start", FIRST_WORDS),
        (
            "start",
            "In shop, from the last commit (a1b2c3d), so without app.py, notes.md, export/. \
             You talk to the keeper: any account, with its usual model.",
        ),
        ("start-typed", "enter send"),
        (
            "start-command",
            "/start and your words behind it: the work begins at once, without a talk /st",
        ),
        ("start-at-once", "enter begin the work"),
        (
            "start-out",
            "ChatGPT is not available as the keeper. ChatGPT is not connected. Enter picks another",
        ),
        ("draft-new", "● At work: 3 files read"),
        ("draft-new", "The keeper is thinking. "),
        (
            "draft",
            "It is your turn. Goal Orders as a file ctrl+g opens it /start begin the work",
        ),
        ("draft-thinking", "The keeper is thinking. "),
        ("draft-turn", "Goal, changed Orders as a file"),
        (
            "draft-start",
            "/start begins the work with the goal as it stands In shop, from the last commit",
        ),
        ("draft-whole", "Goal Orders as a file People can download"),
        ("draft-whole", "- the orders of other people "),
        ("started", "› /start ⎿ The work began. The goal is under Settings."),
        (
            "goal-part",
            "/goal stops the workers, and we change the goal together Measurements and instruments \
             stay. For a small change just tell me. / enter write it out",
        ),
        ("goal-typed", "enter change the goal"),
        (
            "goal-words",
            "/goal stops the workers and says this to the keeper, to change the goal",
        ),
        ("goal-page", "/goal change it esc back"),
        (
            "goal-again",
            "3 tasks stopped › /goal ⎿ The work stopped. Measurements and instruments stay. It is \
             your turn. Tell me what should change. Goal Let people",
        ),
        ("goal-again", "ctrl+g opens it /start go on with the work"),
        ("goal-same", "/start goes on with the goal as it was /start"),
        ("goal-thinking", "The keeper is thinking. "),
        (
            "goal-changed",
            "It is your turn. An instrument is still at work. Goal, changed Let people",
        ),
        ("goal-start", "/start goes on with the goal as it stands now /start"),
        (
            "goal-goes-on",
            "› /start ⎿ The work goes on. The goal is under Settings.",
        ),
        (
            "talk-thinking",
            "Chat Workers Accounts Settings + Dashboard › Show that every even number",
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
            "Keeper any account, with its usual model Stop Let the work finish, then stop Ask for a dashboard a web page that the keeper builds for you Instruments what the keeper built, and what changed Goal Let people download their orders as a CSV file Notifications on End this",
        ),
        ("dropped", "Not in use any more: It counted one list twice."),
        ("page", "Settings Dashboard localhost:4711 › The day first"),
        ("page-trouble", "Settings Dashboard is down"),
        ("watching", "with the new button on them. Watching feed, queue Last result"),
        ("watching-down", "Watching queue is down, feed Last result"),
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
        ("result-opening", "t1.1, since the start One moment esc back"),
        (
            "result",
            "t1.1, since the start 4 files, +3 −3 ropes.md → left-out/ropes.md sea.jpg not text \
             talk.md +2 −3 times.md +1 −0 talk.md # The talk",
        ),
        ("result", " Then the storm. ⋯ - Thank you."),
        ("result-large", "257 files, +9310 −3 ropes.md"),
        ("result-large", "times.md +1 −0 and 253 more talk.md"),
        ("given", "It is on branch hx/csv-export."),
        ("paid", "Claude 1 stopped at 10 % left until "),
        ("stopped", "Stopped. Enter goes on."),
        (
            "finishing",
            "are on it. Nothing new starts, and then I stop.",
        ),
        ("signed-out", "ChatGPT 1 is signed out. Enter signs in."),
        (
            "keeper-out",
            "big-6 is not available as the keeper. ChatGPT 1 is signed out. Enter picks another",
        ),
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
    h.status(&odd.chars().take(200).collect::<String>());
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
    rows(&mut far, (40, 12));
    press(&mut far, &[KeyCode::Down; 20]);
    press(&mut far, &[KeyCode::Right; 20]);
    for size in SIZES {
        for app in [&mut odd_talk, &mut talk, &mut work, &mut far] {
            rows(app, size);
        }
    }
    for size in &SIZES[..SIZES.len() - 1] {
        let far = rows(&mut far, *size).join("\n");
        assert!(far.contains("+ Antigravity"), "{far}");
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

    // The other services, each with its own trouble: a set without a `serve`, and one that is not in
    // use any more, are none.
    assert_eq!(v.services, []);
    h.service("o5", "queue");
    h.service("o6", "feed");
    h.service("o7", "old");
    h.instrument("o8", "old", "dropped", "Enough.");
    h.instrument("o9", "bench", "in_use", "Seven.");
    h.files("o9", &[("run", "#!/bin/sh\n")]);
    std::fs::create_dir_all(dir.join("services/queue")).unwrap();
    std::fs::write(dir.join("services/queue/trouble"), "It failed.").unwrap();
    let services = read_goal(&dir).unwrap().services;
    let services = services
        .iter()
        .map(|s| (s.name.as_str(), s.trouble.as_deref()));
    let all: Vec<_> = services.collect();
    assert_eq!(all, [("feed", None), ("queue", Some("It failed."))]);
}

/// A service that breaks is seen from the chat, and one that runs is said quietly.
#[test]
fn what_is_watched_is_said_beside_the_talk() {
    let mut h = at_rest();
    h.task("t1", "open", "Begin.");
    h.page("o1");
    assert!(!page(&mut app(h.view()), (120, 40)).contains("Watching"));
    let without = rows(&mut app(h.view()), (120, 40));
    for (id, name) in [("o2", "feed"), ("o3", "queue")] {
        h.service(id, name);
    }
    let two = h.view();
    let all = rows(&mut app(two.clone()), (120, 40));
    let (x, y) = place_of(&all, "Watching  feed, queue");
    // Between the workers and the accounts, with air on both sides. The page has its own place.
    let side = |y: usize| all[y].chars().skip(x).collect::<String>();
    assert!(side(y - 2).starts_with("○ Begin.") && side(y - 1).trim().is_empty());
    assert!(side(y + 1).trim().is_empty() && side(y + 2).starts_with("Claude 1"));
    // Without one there is not even air.
    assert_eq!(
        place_of(&without, "39 % left").1 + 2,
        place_of(&all, "39 % left").1
    );

    // Nothing is watched while the goal is stopped or no engine runs.
    for size in [(120, 40), (80, 24)] {
        let (mut stopped, mut down) = (two.clone(), two.clone());
        stopped.stopped = true;
        down.running = false;
        assert!(page(&mut app(two.clone()), size).contains("Watching feed, queue"));
        assert!(!page(&mut app(stopped), size).contains("Watching"));
        assert!(!page(&mut app(down), size).contains("Watching"));
    }

    // One that is down stands first, in red, and a press leads to why.
    let trouble = "The queue failed, exit code 1. I start it again.";
    let mut v = two.clone();
    v.services[1].trouble = Some(trouble.to_string());
    for size in [(120, 40), (80, 24), (60, 20), (40, 12)] {
        let mut a = app(v.clone());
        let mut term = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
        term.draw(|f| a.draw(f)).unwrap();
        let all = rows(&mut a, size);
        let (x, y) = place_of(&all, "queue is down, feed");
        let tone = |x: usize| term.backend().buffer()[(x as u16, y as u16)].fg;
        assert!(tone(x) == STOP && tone(x + 15) != STOP, "{size:?}");
        assert_eq!(click_at(&mut a, (x, y)), None);
        let said = page(&mut a, size);
        assert!(said.contains("Instruments The queue failed"), "{said}");
        press(&mut a, &[KeyCode::Esc]);
        let said = page(&mut a, size);
        assert!(said.contains("Settings Keeper"), "{said}");
    }

    // However many are down, the sets under them can be chosen in sight.
    let mut other = at_rest();
    for n in 1..=5 {
        other.service(&format!("o{n}"), &format!("feed-{n}"));
    }
    let mut all_down = other.view();
    for s in &mut all_down.services {
        s.trouble = Some(format!(
            "The {} failed, exit code 1. I start it again.",
            s.name
        ));
    }
    let mut a = app(all_down);
    choose(&mut a, "Instruments");
    let said = page(&mut a, (40, 12));
    assert!(said.contains("The feed-1 failed"), "{said}");
    let first = clock(other.view().instruments[4].at, Utc::now());
    assert!(said.contains(&format!("feed-5 {first}")), "{said}");

    // What does not fit is counted, and the name of one that is down is cut before what it says.
    let mut many = two.clone();
    for name in ["mail", "prices", "weather-at-sea", "tides"] {
        let mut more = many.services[0].clone();
        more.name = name.to_string();
        many.services.push(more);
    }
    let said = page(&mut app(many.clone()), (120, 44));
    assert!(said.contains("Watching feed, queue and 4 more"), "{said}");
    many.services[4].name = "a-long-name".repeat(6);
    many.services[4].trouble = Some(trouble.to_string());
    let said = page(&mut app(many), (120, 44));
    assert!(said.contains("… is down and 5 more"), "{said}");

    // Whatever the height, it takes no line of a worker, an account or the last result.
    let mut a = scene("work-many");
    let mut b = scene("work-many");
    let mut v = {
        let mut h = at_rest();
        for n in 1..=5 {
            h.task(&format!("t{n}"), "open", &format!("Part {n}."));
        }
        h.view()
    };
    v.accounts = example::eight();
    v.accounts.truncate(3);
    a.show(v.clone());
    v.services = two.services.clone();
    b.show(v);
    let mut seen = 0;
    for high in 12..=50 {
        let side = |a: &mut App| {
            let all = rows(a, (120, high)).into_iter();
            let all = all.map(|r| r.chars().skip(82).collect::<String>());
            let from = all.skip_while(|r| !r.contains("Keeper"));
            from.filter(|r| !r.trim().is_empty()).collect::<Vec<_>>()
        };
        let (without, mut with) = (side(&mut a), side(&mut b));
        with.retain(|r| !r.contains("Watching"));
        seen += usize::from(side(&mut b).len() > with.len());
        // Under the lowest square the keeper has one line in place of two.
        let words = |all: Vec<String>| {
            let all = all.join(" ");
            all.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        assert_eq!(words(with), words(without), "{high}");
    }
    assert!((15..35).contains(&seen), "{seen}");

    // In little room it goes before a worker or an account does, but not while one is down.
    for n in 2..=12 {
        h.task(&format!("t{n}"), "open", &format!("Part {n}."));
    }
    let mut full = h.view();
    for size in [(120, 26), (80, 24)] {
        assert!(!page(&mut app(full.clone()), size).contains("Watching"));
    }
    full.services[1].trouble = Some(trouble.to_string());
    for size in [(120, 26), (120, 16), (80, 24)] {
        let said = page(&mut app(full.clone()), size);
        assert!(said.contains("Watching queue is down, feed"), "{said}");
    }
}

/// What the keeper said about where the goal stands is in sight wherever there is room, with its age.
#[test]
fn the_status_is_in_sight_with_its_age() {
    let text = "Half of it is done. The rest comes next, by about 18:00.";
    let with = |mut v: View, text: &str| {
        let at = Utc::now() - TimeDelta::minutes(12);
        let text = text.to_string();
        v.status = Some(Status { text, at });
        v
    };
    let mut h = at_rest();
    h.page("o1");
    let none = h.view();
    assert_eq!(none.status, None);

    // From the ledger, and there again when the window was closed.
    h.status(text);
    assert_eq!(h.view().status.unwrap().text, text);
    let said = page(&mut app(h.view()), (120, 40));
    assert!(said.contains("just now"), "{said}");

    // Right under the dashboard and above the keeper, in at most three lines. It is plain.
    let mut a = app(with(none.clone(), text));
    let all = rows(&mut a, (120, 40));
    let (x, y) = place_of(&all, "Half of it is done.");
    let side = |all: &[String], y: usize| all[y].chars().skip(x).collect::<String>();
    assert!(
        all[y - 2].contains('▄') || all[y - 2].contains('▀'),
        "{}",
        all[y - 2]
    );
    assert!(side(&all, y - 1).trim().is_empty());
    assert_eq!(side(&all, y + 1).trim(), "next, by about 18:00.");
    assert_eq!(side(&all, y + 2).trim(), "12 min ago");
    assert!(side(&all, y + 3).trim().is_empty());
    assert!(side(&all, y + 4).starts_with("Keeper"));
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| a.draw(f)).unwrap();
    let tone = |y: usize| term.backend().buffer()[(x as u16, y as u16)].fg;
    assert_eq!((tone(y), tone(y + 2)), (INK, FAINT));
    let long = "word ".repeat(40);
    let all = rows(&mut app(with(none.clone(), long.trim())), (120, 40));
    let (_, y) = place_of(&all, "word");
    assert!(side(&all, y + 2).trim().ends_with('…'));
    assert_eq!(side(&all, y + 3).trim(), "12 min ago");

    // The keeper is told that about 90 characters are in sight: the time at the end is one of them.
    let usual = "41 of 44 checks pass. The dates are next, then the empty list, and all of it by about 18:00";
    assert_eq!(usual.len(), 91);
    for size in [(120, 40), (104, 40), (100, 30), (60, 20)] {
        let said = page(&mut app(with(none.clone(), usual)), size);
        assert!(said.contains("18:00"), "{size:?} {said}");
    }

    // Without one there is nothing in its place.
    let all = rows(&mut app(none.clone()), (120, 40));
    let (_, keeper) = place_of(&all, "Keeper");
    assert_eq!(keeper, y);

    // Without a sidebar it stands right above the sentence, in one or two lines.
    let sentence = "No agent is at work.";
    for size in [(100, 30), (80, 24), (60, 20), (40, 12)] {
        let without = rows(&mut app(none.clone()), size);
        assert!(!without.join(" ").contains(" ago"));
        for text in [text, long.trim()] {
            let all = rows(&mut app(with(none.clone(), text)), size);
            let (_, y) = place_of(&all, sentence);
            assert!(
                all[y - 1].trim().ends_with("12 min ago"),
                "{size:?} {all:?}"
            );
            assert_eq!(y, place_of(&without, sentence).1, "{size:?}");
        }
    }
}

/// A press finds the line of what is watched also under a status.
#[test]
fn the_status_moves_no_press_to_another_line() {
    let mut h = at_rest();
    h.service("o1", "feed");
    h.status("Half of it is done.");
    let mut a = app(h.view());
    let (x, y) = place_of(&rows(&mut a, (80, 24)), "Watching  feed");
    assert_eq!(click_at(&mut a, (x, y)), None);
    let said = page(&mut a, (80, 24));
    assert!(said.contains("Instrument feed"), "{said}");

    // The last result and the version that was given lie under it too.
    h.task("t1", "ended", "Write it.");
    h.version("t1.1");
    h.message("n1", "keeper", "Here it is.", Some("t1.1"));
    h.call("c1", Some("t1.1"), Some("ended"), "Good.");
    let opens = Some(Do::ReadChanges(Between {
        since: "t0".to_string(),
        version: "t1.1".to_string(),
    }));
    for words in ["Last result, t1.1", "It is on branch"] {
        let mut a = app(h.view());
        let at = place_of(&rows(&mut a, (80, 24)), words);
        assert_eq!(click_at(&mut a, at), opens, "{words}");
    }
}

/// In little room the dashboard goes first, then what is watched, then the status, which is cut
/// before that and then stands under the talk. A worker and an account go last.
#[test]
fn the_status_goes_before_a_worker_or_an_account_does() {
    let mut h = at_rest();
    for n in 1..=4 {
        h.task(&format!("t{n}"), "open", &format!("Part {n}."));
    }
    h.service("o1", "feed");
    let without = h.view();
    h.status(&"word ".repeat(40));
    let v = h.view();
    let (mut seen, mut under) = ([0; 4], 0);
    for high in 12..=45 {
        let halves = |v: &View| {
            let all = rows(&mut app(v.clone()), (120, high));
            let part = |from: usize, most: usize| {
                let of = |r: &String| r.chars().skip(from).take(most).collect::<String>();
                all.iter().map(of).collect::<Vec<_>>()
            };
            (part(0, 81), part(82, 38))
        };
        let ((left, side), (_, plain)) = (halves(&v), halves(&without));
        let count = |all: &[String], what: &str| all.iter().filter(|r| r.contains(what)).count();
        for what in ["Part ", "more", "Claude 1", "ChatGPT 1", "left"] {
            assert_eq!(count(&side, what), count(&plain, what), "{high} {what}");
        }
        let lines = count(&side, "word");
        seen[lines] += 1;
        assert_eq!(count(&side, "just now"), usize::from(lines > 0));
        // It is in one place or in the other.
        let below = count(&left, "just now");
        assert!(below + usize::from(lines > 0) <= 1, "{high}");
        under += below;
        // What is watched is gone before the status loses a line.
        assert!(lines == 3 || count(&side, "Watching") == 0, "{high}");
        // And the dashboard is small before that.
        let is_large = count(&side, "A web page") == 1;
        assert!(!is_large || count(&side, "Watching") == 1, "{high}");
    }
    assert!(seen.iter().all(|n| *n > 0) && under > 0, "{seen:?} {under}");

    // Under the talk it keeps one line, also where the tasks have no room for all of them.
    let said = page(&mut app(v), (80, 24));
    assert!(
        said.contains("just now") && said.contains("Part 4."),
        "{said}"
    );
    for n in 5..=12 {
        h.task(&format!("t{n}"), "open", &format!("Part {n}."));
    }
    let said = page(&mut app(h.view()), (80, 24));
    assert!(
        said.contains("just now") && said.contains("Part 4. and 8 more"),
        "{said}"
    );
}

/// An account that was removed is nowhere, and a keeper that was chosen on it is still the one.
#[test]
fn a_removed_account_is_not_shown() {
    let root = tempfile::tempdir().unwrap();
    let accounts = root.path().join("accounts");
    std::fs::create_dir_all(&accounts).unwrap();
    let project = root.path().join("shop");
    std::fs::create_dir(&project).unwrap();
    let write = |a: &Account| {
        let json = serde_json::to_string(a).unwrap();
        std::fs::write(accounts.join(format!("{}.json", a.id)), json).unwrap();
    };
    let mut gone = account("claude-1", None);
    write(&gone);
    write(&account("codex-1", None));
    let choice = json!({"who": "claude-1/big", "at": Utc::now()});
    std::fs::write(root.path().join("keeper.json"), choice.to_string()).unwrap();
    let read = || hx_tui::alpha::data::read(root.path(), &project).unwrap();
    assert_eq!(read().keeper.as_deref(), Some("claude-1/big"));
    (gone.selected, gone.removal) = (false, Some(Removal::Done));
    write(&gone);
    let v = read();
    assert_eq!(v.keeper.as_deref(), Some("claude-1/big"));
    let ids: Vec<&str> = v.accounts.iter().map(|a| a.id.as_str()).collect();
    assert_eq!((ids, v.others.len()), (vec!["codex-1"], 0));
    // Without a file, or with one that nobody can read, the notifications are on.
    assert!(!v.is_quiet);
    notices::turn(root.path(), false).unwrap();
    assert!(read().is_quiet);
    std::fs::write(root.path().join("notifications.json"), "").unwrap();
    assert!(!read().is_quiet);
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
    assert!(words(&mut a).contains("Settings + Dashboard It was wrong."));
    press(&mut a, &[KeyCode::Esc]);
    assert_eq!(enter(&mut a), Some(Do::Read("o2".into())));
    // What is chosen stays chosen when a new set comes, also behind the files.
    let mut b = app(h.view());
    choose(&mut b, "Instruments");
    press(&mut b, &[KeyCode::Down; 2]);
    let mut more = h.view();
    more.instruments.push(more.instruments[4].clone());
    b.show(more.clone());
    assert_eq!(enter(&mut b), Some(Do::Read("o3".into())));
    b.show_papers("Its files.".to_string());
    more.instruments.push(more.instruments[4].clone());
    b.show(more);
    press(&mut b, &[KeyCode::Esc]);
    assert_eq!(enter(&mut b), Some(Do::Read("o3".into())));
    // Once none is in use, it says so, and why.
    let mut none = h.view();
    none.instruments.truncate(2);
    let mut b = app(none);
    choose(&mut b, "Instruments");
    let says = "The keeper decides by itself, without one. It was wrong.";
    assert!(words(&mut b).contains(says));
    // From there to the settings, where the entry is still chosen, and then to the chat.
    press(&mut a, &[KeyCode::Esc]);
    assert!(words(&mut a).contains("Leave, work goes on"));
    assert_eq!(enter(&mut a), None);
    assert_eq!(enter(&mut a), Some(Do::Read("o5".into())));
    press(&mut a, &[KeyCode::Esc; 2]);
    assert!(words(&mut a).contains("› Do it"));
}

/// From the chat, the settings and the workers, and Esc leads back there.
#[test]
fn a_result_is_read_from_where_it_is_named() {
    let mut h = at_rest();
    let none = settings_words(&h);
    assert!(!none.contains("Read the last result"), "{none}");
    h.task("t1", "ended", "Write it.");
    h.task("t2", "ended", "Look at it.");
    h.version("t1.1");
    h.message("n1", "keeper", "Here it is.", Some("t1.1"));
    let of = |since: &str, version: &str| Between {
        since: since.to_string(),
        version: version.to_string(),
    };
    let opens = Some(Do::ReadChanges(of("t0", "t1.1")));

    // The sentence names the version that was given, and the result of a call its own.
    let mut a = app(h.view());
    assert_eq!(click(&mut a, "It is on branch"), opens);
    assert!(words(&mut a).contains("t1.1, since the start One moment"));
    // What was read for another page does not stand here.
    a.show_changes(&of("t0", "t9.1"), Err("Not this.".to_string()));
    assert!(words(&mut a).contains("One moment"));
    let mut evil = changes();
    evil.files[2].name = "a\u{1b}[31m\nb".to_string();
    evil.files[2].lines[2] = Changed::Out("gone\u{1b}[2J\u{202e}".to_string());
    a.show_changes(&of("t0", "t1.1"), Ok(evil));
    let said = page(&mut a, (80, 24));
    let all = "a[31m b +2 −3 times.md +1 −0 a[31m b # The talk - gone[2J - First the ropes. +";
    assert!(said.contains(all), "{said}");
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| a.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let tone = |sign: &str| {
        let row = (0..24).find(|y| buf[(3, *y)].symbol() == sign).unwrap();
        buf[(3, row)].fg
    };
    assert_eq!((tone("+"), tone("-")), (IN, OUT), "as in the talk");
    let mut large = changes();
    large.come = 9_310;
    a.show_changes(&of("t0", "t1.1"), Ok(large));
    words(&mut a);
    press(&mut a, &[KeyCode::End]);
    assert!(page(&mut a, (80, 24))
        .ends_with("storm: 9 minutes Not shown: 9307 more changed lines. esc back"));
    a.show_changes(&of("t0", "t1.1"), Ok(Changes::default()));
    assert!(words(&mut a).contains("t1.1, since the start Nothing changed."));
    press(&mut a, &[KeyCode::Esc]);
    assert!(words(&mut a).contains("● Here it is."));
    // It is too late now.
    a.show_changes(&of("t0", "t1.1"), Err("Too late.".to_string()));
    assert!(!words(&mut a).contains("Too late."));

    assert_eq!(choose(&mut a, "Read the last result"), opens);
    a.show_changes(
        &of("t0", "t1.1"),
        Err("I could not read it: no.".to_string()),
    );
    assert!(words(&mut a).contains("I could not read it: no."));
    press(&mut a, &[KeyCode::Esc]);
    let said = words(&mut a);
    assert!(said.contains("Read the last result t1.1, on branch hx/csv-export"));
    assert_eq!(enter(&mut a), opens, "it is still chosen");
    a.paste("Thanks");
    assert_eq!(a.composer.text(), "Thanks", "typing talks to the keeper");

    // The last version of a task, since the one that it began with.
    let mut v = h.view();
    v.versions.push(hx_core::keeper::Version {
        id: "t2.1".to_string(),
        task: "t2".to_string(),
        from: Some("t1.1".to_string()),
        ..v.versions[1].clone()
    });
    let mut a = app(v.clone());
    press(&mut a, &[KeyCode::Tab]);
    let second = Some(Do::ReadChanges(of("t1.1", "t2.1")));
    assert!(words(&mut a).contains("enter result"));
    assert_eq!(enter(&mut a), second);
    assert!(words(&mut a).contains("t2.1, since t1.1"));
    press(&mut a, &[KeyCode::Esc]);
    assert_eq!(click(&mut a, "t1 Write"), None, "one press chooses");
    assert_eq!(click(&mut a, "t1 Write"), opens);
    v.versions.clear();
    let mut a = app(v);
    press(&mut a, &[KeyCode::Tab]);
    assert!(!words(&mut a).contains("enter result"));
    assert_eq!(enter(&mut a), None);

    // Beside the talk and under it, the result of a call.
    h.call("c1", Some("t2.1"), Some("ended"), "Good.");
    let of_call = Some(Do::ReadChanges(of("t0", "t2.1")));
    assert_eq!(click(&mut app(h.view()), "Last result"), of_call);
    let mut a = app(h.view());
    let place = place_of(&rows(&mut a, (120, 36)), "Last result");
    assert_eq!(click_at(&mut a, place), of_call);
}

fn settings_words(h: &Home) -> String {
    let mut a = app(h.view());
    press(&mut a, &[KeyCode::BackTab]);
    words(&mut a)
}

#[test]
fn the_owner_lets_the_work_finish_before_it_stops() {
    let mut h = Home::new("Do it");
    let ends = "Let the work finish, then stop";
    // With nothing at work it would be the same as Stop.
    let mut a = app(h.view());
    click(&mut a, "Settings");
    assert!(!words(&mut a).contains(ends));
    h.task("t1", "running", "Begin.");
    h.session("w1", Some("t1"), "claude-1");
    let mut v = h.view();
    let mut a = app(v.clone());
    assert_eq!(choose(&mut a, ends), Some(Do::Finish));

    let now = Utc::now();
    v.is_finishing = true;
    let then = "Nothing new starts, and then I stop.";
    assert_eq!(sentence(&v, now), format!("1 worker is on it. {then}"));
    for (item, does) in [("Go on", Do::GoOn), ("Stop", Do::Stop)] {
        let mut a = app(v.clone());
        assert_eq!(choose(&mut a, item), Some(does));
        click(&mut a, "Settings");
        assert!(!words(&mut a).contains(ends));
    }
    // It does not hide that nobody could answer: Enter still leads to who is the keeper.
    v.keeper = Some("agy".to_string());
    let mut a = app(v.clone());
    a.paste("How long?");
    assert_eq!(enter(&mut a), Some(Do::AskModels));

    v.sessions.clear();
    h.call("c1", None, None, "");
    v.calls = h.view().calls;
    let says = format!("An instrument is at work. {then}");
    assert_eq!(sentence(&v, now), says);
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
    assert_eq!(enter(&mut a), Some(Do::Talk("Do it".into())));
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

fn image(words: &str) -> Copied {
    Copied::Image(Image {
        kind: "png".to_string(),
        bytes: Arc::new(words.as_bytes().to_vec()),
    })
}

/// Ctrl+V, and what is on the clipboard then.
fn pastes(a: &mut App, copied: Copied) {
    let ctrl_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
    assert_eq!(a.key(ctrl_v), Some(Do::Paste));
    a.pasted(Ok(copied));
}

#[test]
fn an_image_is_a_piece_of_the_text() {
    let mut h = at_rest();
    std::fs::create_dir(h.dir.path().join("images")).unwrap();
    std::fs::write(h.dir.path().join("images/2.png"), "").unwrap();
    let mut a = app(h.view());
    a.paste("Like ");
    pastes(&mut a, image("three"));
    // It is deleted like any other text, and the next one has its number.
    press(&mut a, &[KeyCode::Backspace]);
    assert_eq!(a.composer.text(), "Like [image 3");
    pastes(&mut a, image("three"));
    assert_eq!(a.composer.text(), "Like [image 3[image 3]");
    a.composer
        .key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    pastes(&mut a, image("three"));
    a.paste(" or ");
    pastes(&mut a, image("four"));
    let said = "[image 3] or [image 4]";
    assert!(words(&mut a).contains(said));
    assert_eq!(enter(&mut a), Some(Do::Say(said.to_string())));
    // While that is on its way its numbers are taken.
    pastes(&mut a, image("five"));
    assert_eq!(a.composer.text(), "[image 5]");
    a.end(Some("No answer yet.".to_string()));
    assert_eq!(a.composer.text(), format!("{said}\n[image 5]"));

    h.message("n9", "owner", said, None);
    let mut a = app(h.view());
    assert!(words(&mut a).contains(said), "the talk shows it too");
}

#[test]
fn what_was_copied_goes_with_the_words_that_it_was_pasted_into() {
    let mut a = app(at_rest().view());
    // In Workers and Settings a paste opens the chat, as any other.
    press(&mut a, &[KeyCode::Tab]);
    a.paste("As here: ");
    // Some terminals send this when no text was copied.
    assert_eq!(a.paste(""), Some(Do::Paste));
    assert_eq!(enter(&mut a), None, "it is still being read");
    a.pasted(Ok(image("one")));
    let said = "As here: [image 1]".to_string();
    assert_eq!(enter(&mut a), Some(Do::Say(said)));
    a.end(None);

    pastes(&mut a, Copied::Text("words".to_string()));
    assert_eq!(a.composer.text(), "words");
    pastes(&mut a, Copied::Nothing);
    assert!(words(&mut a).contains("There is no image and no text on the clipboard"));
    assert_eq!(a.paste(""), Some(Do::Paste));
    a.pasted(Err(std::io::Error::other("xclip is missing")));
    assert!(words(&mut a).contains("I could not paste what you copied: xclip is missing."));
    assert_eq!(enter(&mut a), Some(Do::Say("words".to_string())));
    a.end(None);

    // Two at once: the words wait for both.
    assert_eq!(a.paste(""), Some(Do::Paste));
    assert_eq!(a.paste(""), Some(Do::Paste));
    a.pasted(Ok(image("one")));
    assert_eq!(enter(&mut a), None, "the second one is still being read");
    a.pasted(Ok(image("one")));
    let said = "[image 1][image 2]".to_string();
    assert_eq!(enter(&mut a), Some(Do::Say(said)));
    a.end(None);

    // Where there is no field nothing is read.
    choose(&mut a, "Accounts");
    assert_eq!(a.paste(""), None);
}

/// The clipboard may take seconds to answer, and the owner goes on meanwhile.
#[test]
fn what_was_copied_reaches_the_field_whatever_is_in_front_by_then() {
    let mut blocked = at_rest().view();
    blocked.keeper = Some("agy".to_string());
    type GoesOn = fn(&mut App);
    let goes_on: [(&str, View, GoesOn); 4] = [
        ("the keeper", blocked, |a| {
            assert_eq!(enter(a), Some(Do::AskModels));
        }),
        ("the accounts", at_rest().view(), |a| {
            click(a, "Accounts");
        }),
        ("the list", at_rest().view(), |a| {
            press(a, &[KeyCode::Esc; 2]);
        }),
        ("the panel", no_goal(&["claude-1"]), |a| {
            press(a, &[KeyCode::Tab]);
        }),
    ];
    for (front, view, goes_on) in goes_on {
        let copied = [
            (Copied::Text("commas".to_string()), "As here: commas"),
            (image("one"), "As here: [image 1]"),
        ];
        for (copied, typed) in copied {
            let mut a = app(view.clone());
            a.paste("As here: ");
            assert_eq!(a.paste(""), Some(Do::Paste));
            goes_on(&mut a);
            a.pasted(Ok(copied));
            assert_eq!(a.composer.text(), typed, "{front}");
        }
    }
}

#[test]
fn an_image_that_is_dropped_on_the_window_is_taken() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a shot.png");
    std::fs::write(&file, "one").unwrap();
    let path = file.display().to_string();
    let mut a = app(no_goal(&["claude-1"]));
    a.paste("Make it like ");
    a.paste(&path.replace(' ', "\\ "));
    let typed = "Make it like [image 1]";
    assert_eq!(a.composer.text(), typed);
    a.paste(&format!(", see {path}"));
    assert_eq!(a.composer.text(), format!("{typed}, see {path}"));
    a.composer = Default::default();
    let large = std::fs::File::create(&file).unwrap();
    large.set_len(IMAGE_MAX_BYTES + 1).unwrap();
    a.paste(&path);
    assert_eq!(a.composer.text(), path);
    let why = "I took only the path of this image: it is larger than 20 MB.";
    assert!(words(&mut a).contains(why));
}

#[test]
fn a_file_is_named_with_an_at_and_a_few_letters() {
    // In the chat, and where the goal is written.
    for view in [at_rest().view(), no_goal(&["claude-1"])] {
        let mut a = app(view);
        names(&mut a, "See @order");
        let all = rows(&mut a, (80, 24)).join("\n");
        let at = |words: &str| {
            all.find(words)
                .unwrap_or_else(|| panic!("no {words} in {all}"))
        };
        assert!(at("old/order.py") < at("app/orders.py"));
        assert!(at("app/orders.py") < at("checks/orders/prices.txt"));
        assert!(!all.contains("prices.py") && all.contains("enter select"));

        let typed = |a: &App| a.composer.text().to_string();
        press(&mut a, &[KeyCode::Down, KeyCode::Down, KeyCode::Up]);
        assert_eq!(enter(&mut a), None, "it chooses and does not send");
        assert_eq!(typed(&a), "See @app/orders.py ");
        assert!(!words(&mut a).contains("old/order.py"));
        // More letters choose anew, and Tab does the same as Enter.
        a.composer.insert("and @pric");
        words(&mut a);
        press(&mut a, &[KeyCode::Down, KeyCode::Char('e')]);
        words(&mut a);
        press(&mut a, &[KeyCode::Tab]);
        assert_eq!(typed(&a), "See @app/orders.py and @app/prices.py ");
        assert!(matches!(enter(&mut a), Some(Do::Say(_) | Do::Talk(_))));
    }
}

#[test]
fn esc_closes_the_list_of_files_and_nothing_else() {
    // Behind the command too the list is in sight, and what the command does comes after it.
    let mut a = app(no_goal(&["claude-1"]));
    names(&mut a, "/start with @ord");
    assert!(words(&mut a).contains("old/order.py"));
    esc(&mut a);
    assert!(words(&mut a).contains("the work begins at once"));

    let mut h = at_rest();
    h.session("w4", None, "claude-1");
    let mut a = app(h.view());
    names(&mut a, "See @ord");
    assert_eq!(esc(&mut a), None, "the keeper goes on");
    assert!(!words(&mut a).contains("old/order.py"));
    assert_eq!(a.composer.text(), "See @ord");
    // It stays closed for this name, and the keys do what they do without it.
    press(&mut a, &[KeyCode::Char('e')]);
    assert!(!words(&mut a).contains("old/order.py"));
    assert_eq!(enter(&mut a), Some(Do::Say("See @orde".to_string())));
    a.end(None);
    a.composer.insert("@ord");
    assert!(words(&mut a).contains("old/order.py"));
    esc(&mut a);
    assert_eq!(esc(&mut a), Some(Do::Interrupt));
}

/// Whatever was in front meanwhile, the next Enter sends the words as they are.
#[test]
fn a_list_of_files_that_was_closed_stays_closed_behind_another_page() {
    let look = || Some(Do::Say("Look at @ord".to_string()));
    let mut a = app(at_rest().view());
    names(&mut a, "Look at @ord");
    esc(&mut a);
    for code in [KeyCode::Tab, KeyCode::BackTab] {
        press(&mut a, &[code]);
        words(&mut a);
    }
    assert_eq!(enter(&mut a), look());
    // What did not arrive comes back while the owner looks at the workers.
    press(&mut a, &[KeyCode::Tab]);
    words(&mut a);
    a.end(Some("No answer yet.".to_string()));
    words(&mut a);
    press(&mut a, &[KeyCode::BackTab]);
    assert_eq!(enter(&mut a), look());
    // One that is open is there again.
    a.end(None);
    a.composer.insert("@ord");
    assert!(words(&mut a).contains("old/order.py"));
    click(&mut a, "Workers");
    assert!(!words(&mut a).contains("old/order.py"));
    click(&mut a, "Chat");
    assert!(words(&mut a).contains("old/order.py"));
}

#[test]
fn without_a_file_that_fits_the_keys_do_what_they_do_else() {
    for typed in ["me@order", "@", "@nothing", "@old/order.py", "@order "] {
        let mut a = app(at_rest().view());
        names(&mut a, "@ord");
        a.composer = Default::default();
        a.composer.insert(typed);
        assert!(!words(&mut a).contains("enter select"), "{typed}");
        let said = typed.trim().to_string();
        assert_eq!(enter(&mut a), Some(Do::Say(said)), "{typed}");
    }
    // What Up brings back is no name that is being typed.
    let mut h = at_rest();
    h.message("n8", "owner", "First.", None);
    h.message("n9", "owner", "Ask @ord", None);
    let mut a = app(h.view());
    names(&mut a, "@ord");
    a.composer = Default::default();
    for said in ["Ask @ord", "First."] {
        words(&mut a);
        press(&mut a, &[KeyCode::Up]);
        assert_eq!(a.composer.text(), said);
    }
}

/// The keys that move in the text get through a name, and what hx puts into the field is as it was.
#[test]
fn a_name_that_nobody_is_typing_opens_no_list() {
    let mut h = at_rest();
    h.message("n9", "owner", "Ask @ord", None);
    let mut a = app(h.view());
    names(&mut a, "@ord");
    a.composer = Default::default();
    a.composer.insert("one\n@old/order.py\ntwo");
    for _ in 0..2 {
        words(&mut a);
        press(&mut a, &[KeyCode::Up]);
    }
    a.composer.insert("|");
    assert_eq!(a.composer.text(), "one|\n@old/order.py\ntwo");

    // It did not arrive, and the next Enter sends the same words.
    let said = || Some(Do::Say("Ask @ord".to_string()));
    a.composer = Default::default();
    a.composer.insert("Ask @ord");
    words(&mut a);
    esc(&mut a);
    assert_eq!(enter(&mut a), said());
    words(&mut a);
    a.end(Some("No answer yet.".to_string()));
    assert!(!words(&mut a).contains("enter select"));
    assert_eq!(enter(&mut a), said());
    a.end(None);

    // Neither does it when the owner goes back to it.
    words(&mut a);
    for code in [KeyCode::Esc, KeyCode::Esc, KeyCode::Up, KeyCode::Enter] {
        press(&mut a, &[code]);
        words(&mut a);
    }
    press(&mut a, &[KeyCode::Enter]);
    assert_eq!(a.composer.text(), "Ask @ord");
    assert!(!words(&mut a).contains("enter select"));
}

#[test]
fn while_files_are_offered_tab_is_named_nowhere_as_the_key_of_the_next_part() {
    let mut a = app(at_rest().view());
    let is_named = |a: &mut App| rows(a, (140, 42)).join(" ").contains("tab next");
    assert!(is_named(&mut a));
    names(&mut a, "See @ord");
    assert!(!is_named(&mut a));
    esc(&mut a);
    assert!(is_named(&mut a));
}

#[test]
fn a_file_is_taken_with_the_mouse() {
    let mut a = app(at_rest().view());
    names(&mut a, "See @ord");
    assert_eq!(click(&mut a, "app/orders.py"), None);
    assert_eq!(a.composer.text(), "See @app/orders.py ");
}

/// The line of air above them had the last result under it.
#[test]
fn what_the_offered_files_cover_cannot_be_pressed() {
    let mut h = at_rest();
    h.call("c1", Some("t1.1"), Some("ended"), "41 of 44");
    for typed in ["@dates", "@ord"] {
        let mut a = app(h.view());
        assert!(words(&mut a).contains("Last result, t1.1"));
        names(&mut a, typed);
        let all = rows(&mut a, (80, 24));
        let blank = (0..all.len()).filter(|y| all[*y].trim().is_empty());
        for y in blank {
            assert_eq!(click_at(&mut a, (10, y)), None, "{typed} {y} {all:#?}");
        }
    }
}

#[test]
fn the_files_are_read_when_a_name_begins_and_again_after_a_while() {
    let mut a = app(at_rest().view());
    a.composer.insert("me@");
    assert!(!a.wants_files());
    a.composer.insert(" @");
    assert!(a.wants_files());
    assert!(!a.wants_files(), "they are on their way");
    a.show_files(vec!["new.txt".to_string()]);
    a.composer.insert("n");
    assert!(words(&mut a).contains("new.txt"));
    assert!(!a.wants_files());
    a.now += TimeDelta::minutes(2);
    assert!(a.wants_files());
    a.show_files(vec!["newer.txt".to_string()]);
    assert!(words(&mut a).contains("newer.txt"));
}

#[test]
fn the_files_are_those_that_git_names_and_else_those_that_are_not_hidden() {
    // It runs in a process of its own: what the owner ignores everywhere counts, and what their
    // terminal says of another repository does not.
    let Some(project) = std::env::var_os("PROJECT") else {
        let dir = tempfile::tempdir().unwrap();
        let place = |name: &str| {
            std::fs::create_dir_all(dir.path().join(name)).unwrap();
            dir.path().join(name)
        };
        std::fs::write(place("home/.config/git").join("ignore"), "*.own\n").unwrap();
        git(&place("other"), &["init", "-q"]);
        let name = "the_files_are_those_that_git_names_and_else_those_that_are_not_hidden";
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env("HOME", place("home"))
            .env_remove("XDG_CONFIG_HOME")
            .env("GIT_DIR", place("other/.git"))
            .env("PROJECT", place("project"))
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.contains("1 passed"), "{said}");
        return;
    };
    let project = Path::new(&project);
    for file in ["b.txt", "in/é a.txt", "in/.hidden", "out/big.bin", ".rules"] {
        let file = project.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "x").unwrap();
    }
    symlink("in", project.join("link")).unwrap();
    let all = ["b.txt", "in/é a.txt", "link", "out/big.bin"];
    assert_eq!(files_of(project, MOST_FILES), all);
    git(project, &["init", "-q"]);
    std::fs::write(project.join(".gitignore"), "out/\n").unwrap();
    std::fs::write(project.join("a.own"), "x").unwrap();
    git(project, &["add", "b.txt", ".gitignore"]);
    let named = [
        ".gitignore",
        ".rules",
        "b.txt",
        "in/.hidden",
        "in/é a.txt",
        "link",
    ];
    assert_eq!(files_of(project, MOST_FILES), named);
    // Of too many those near the top stay, however many new ones lie below them.
    std::fs::create_dir_all(project.join("a/lot")).unwrap();
    for n in 0..9 {
        std::fs::write(project.join(format!("a/lot/{n}")), "x").unwrap();
    }
    let near = [".gitignore", ".rules", "b.txt", "link"];
    assert_eq!(files_of(project, 4), near);
    assert!(files_of(&project.join("nowhere"), MOST_FILES).is_empty());
}

/// The settings of a project can name one that brings what is missing.
#[test]
fn looking_at_a_project_starts_no_program_that_fetches() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("shop");
    std::fs::create_dir(&project).unwrap();
    git(&project, &["init", "-q"]);
    std::fs::write(project.join(".gitignore"), "out/\n").unwrap();
    git(&project, &["add", ".gitignore"]);
    git(&project, &["commit", "-qm", "One"]);
    git(&project, &["update-index", "--skip-worktree", ".gitignore"]);
    std::fs::remove_file(project.join(".gitignore")).unwrap();
    std::fs::write(project.join("new.txt"), "x").unwrap();
    // `printf 'out/\n' | git hash-object --stdin`
    let missing = "89/f9ac04aac6c8ee66e158853e7d0439b3ec782d";
    std::fs::remove_file(project.join(".git/objects").join(missing)).unwrap();
    let (program, ran) = (dir.path().join("program"), dir.path().join("ran"));
    std::fs::write(&program, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    for (name, value) in [
        ("core.repositoryformatversion", "1"),
        ("extensions.partialClone", "origin"),
        ("remote.origin.promisor", "true"),
        ("remote.origin.url", "/nowhere"),
        ("remote.origin.uploadpack", program.to_str().unwrap()),
    ] {
        git(&project, &["config", name, value]);
    }
    assert_eq!(files_of(&project, MOST_FILES), [".gitignore", "new.txt"]);
    assert!(start_line(&project).contains("from the last commit"));
    assert!(!ran.exists());
    // The program is one that git would start.
    git(&project, &["status"]);
    assert!(ran.exists());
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
fn a_draft_is_not_lost_when_a_message_fails_while_an_earlier_one_is_looked_at() {
    let mut a = app(at_rest().view());
    a.paste("Send this");
    let act = enter(&mut a).unwrap();
    a.begin(&act);
    a.paste("my long draft");
    words(&mut a);
    press(&mut a, &[KeyCode::Up]);
    assert_eq!(a.composer.text(), "Do it");
    a.end(Some("No answer yet.".to_string()));
    assert_eq!(a.composer.text(), "Send this\nmy long draft");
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
    let last = "Goal Do it Notifications on End this, start something new Leave, work goes on";
    let none = "Ask for a dashboard a web page that the keeper builds for you";
    assert_eq!(shown(h.view()), format!("{first} {none} {last}"));
    let quiet = h.view();
    h.page("o3");
    // The history of the instruments is there once there is one.
    let page = "Open the dashboard http://localhost:4711 Instruments what the keeper built, and \
        what changed";
    assert_eq!(shown(h.view()), format!("{first} {page} {last}"));
    let open = Some(Do::OpenPage(4711));
    assert_eq!(choose(&mut app(h.view()), "Open the dashboard"), open);
    assert_eq!(click(&mut app(h.view()), "Dashboard"), open);
    let mut v = quiet.clone();
    v.stopped = true;
    let stopped = shown(v);
    assert!(stopped.contains("Go on") && !stopped.contains("work goes on"));
    // Before there is a goal, and while it is worked out, nothing is at work that could be stopped.
    let keeper = "Keeper any account, with its usual model";
    let none = shown(no_goal(&["claude-1"]));
    assert_eq!(none, format!("{keeper} Notifications on Leave"));
    let mut draft = Home::draft("Do it").view();
    let last = "Notifications on End this, start something new Leave";
    assert_eq!(shown(draft.clone()), format!("{keeper} {last}"));
    draft.draft = Some("# **Do** it\nand more".to_string());
    assert_eq!(shown(draft), format!("{keeper} Goal Do it {last}"));

    // One switch for every project. The settings stay in front.
    let mut a = app(quiet.clone());
    assert_eq!(choose(&mut a, "Notifications"), Some(Do::Notify(false)));
    a.turn_notifications(false);
    assert!(words(&mut a).contains("Notifications off"));
    assert_eq!(enter(&mut a), Some(Do::Notify(true)));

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

/// The account is turned on, or off.
fn turn(id: &str, is_on: bool) -> Option<Do> {
    Some(Do::Select {
        account: id.to_string(),
        is_on,
        stop: false,
    })
}

/// Turns an account on or off as the window does: it writes that down, and shows it.
fn carried_out(a: &mut App, act: Option<Do>) {
    let Some(Do::Select { account, is_on, .. }) = act else {
        panic!("{act:?}");
    };
    a.turn(&account, is_on);
}

fn key(a: &mut App, code: KeyCode) -> Option<Do> {
    words(a);
    a.now += TimeDelta::seconds(1);
    a.key(KeyEvent::new(code, KeyModifiers::NONE))
}

#[test]
fn an_account_is_added_and_then_enter_goes_on() {
    let sign_in = |vendor, account: Option<&str>| {
        let account = account.map(String::from);
        Some(Do::SignIn { vendor, account })
    };
    let vendor = ProviderKind::Codex;
    // Without any, the page is the choice of what to add.
    for (keys, vendor) in [
        (&[][..], ProviderKind::Claude),
        (&[KeyCode::Down], ProviderKind::Codex),
        (&[KeyCode::Right], ProviderKind::Codex),
        (&[KeyCode::Right; 3], ProviderKind::Agy),
        (&[KeyCode::Right, KeyCode::Left], ProviderKind::Claude),
    ] {
        let mut a = app(no_goal(&[]));
        press(&mut a, keys);
        assert_eq!(enter(&mut a), sign_in(vendor, None));
    }

    // It is there with the next look, on and chosen, and Enter goes on. Esc does not.
    let mut a = app(no_goal(&[]));
    a.connected(&account("codex-1", None));
    a.show(no_goal(&[]));
    a.show(no_goal(&["claude-1", "codex-1"]));
    let said = words(&mut a);
    assert!(said.contains("ChatGPT 1 is connected."), "{said}");
    assert_eq!(lifted(&mut a, (80, 24)), "ChatGPT 1");
    press(&mut a, &[KeyCode::Tab]);
    assert!(panel_rows(&mut a).join(" ").starts_with("Go back Leave"));
    press(&mut a, &[KeyCode::Esc]);
    let foot = "enter go on space turn off x remove r rename a add tab menu";
    assert!(words(&mut a).contains(foot));
    assert_eq!(enter(&mut a), None);
    assert!(words(&mut a).contains(FIRST_WORDS));

    // Another one: `a`, from any of them, and the vendor. Esc leads back as from everywhere.
    choose(&mut a, "Accounts");
    assert_eq!(key(&mut a, KeyCode::Char('a')), None);
    let said = words(&mut a);
    assert!(said.contains("Add an account"), "{said}");
    assert!(said.contains("Agents have full access to this computer."));
    assert_eq!(enter(&mut a), sign_in(ProviderKind::Claude, None));
    press(&mut a, &[KeyCode::Down]);
    assert_eq!(enter(&mut a), sign_in(vendor, None));
    press(&mut a, &[KeyCode::Down; 5]);
    assert_eq!(enter(&mut a), sign_in(ProviderKind::Agy, None));
    // Space and `x` are for accounts.
    assert_eq!(key(&mut a, SPACE), None);
    assert_eq!(key(&mut a, KeyCode::Char('x')), None);
    press(&mut a, &[KeyCode::Left]);
    assert_eq!(lifted(&mut a, (80, 24)), "ChatGPT 1", "out of it");

    // An account that lost its sign-in is asked for by its name.
    let mut v = at_rest().view();
    v.accounts.remove(0);
    v.accounts[0].signed_in = false;
    let mut a = app(v);
    assert!(words(&mut a).contains("ChatGPT 1 is signed out. Enter signs in."));
    assert_eq!(enter(&mut a), sign_in(vendor, Some("codex-1")));
    click(&mut a, "Accounts");
    assert_eq!(enter(&mut a), sign_in(vendor, Some("codex-1")));
}

/// The space bar decides at once: nothing waits to be saved.
#[test]
fn the_space_bar_turns_an_account_on_and_off_at_once() {
    let mut v = no_goal(&[]);
    v.others = vec![here("codex-1"), here("claude-1")];
    let mut a = app(v);
    assert_eq!(enter(&mut a), None);
    let first = "Turn on an account that is signed in first, with the space bar.";
    assert!(page(&mut a, (80, 24)).contains(first));
    press(&mut a, &[KeyCode::Right, KeyCode::Left]);
    let act = key(&mut a, SPACE);
    assert_eq!(act, turn("claude-1", true));
    // The switch shows it, and there is nothing to wait for.
    carried_out(&mut a, act);
    let said = page(&mut a, (80, 24));
    assert!(said.contains("Claude 1 on ChatGPT 1 off"), "{said}");
    assert!(said.contains("enter go on space turn off"), "{said}");
    let act = key(&mut a, SPACE);
    assert_eq!(act, turn("claude-1", false));
    carried_out(&mut a, act);
    assert!(page(&mut a, (80, 24)).contains("Claude 1 off ChatGPT 1 off"));
    assert_eq!(enter(&mut a), None, "one has to be on");

    // One that is signed out can be turned off and on too. It alone does not lead on.
    let mut v = no_goal(&["claude-1", "claude-2"]);
    v.accounts[0].signed_in = false;
    let mut a = app(v);
    choose(&mut a, "Accounts");
    assert!(page(&mut a, (80, 24)).contains("Claude 1 paused Claude 2 on"));
    let act = key(&mut a, SPACE);
    assert_eq!(act, turn("claude-1", false));
    carried_out(&mut a, act);
    assert!(page(&mut a, (80, 24)).contains("Claude 1 off Claude 2 on"));
    assert_eq!(key(&mut a, SPACE), turn("claude-1", true));
}

/// With agents at work on it, the owner says what becomes of them.
#[test]
fn an_account_can_be_turned_off_during_work() {
    let mut h = at_rest();
    h.task("t1", "running", "One.");
    h.task("t2", "running", "Two.");
    h.session("w8", Some("t1"), "claude-1");
    h.session("w9", Some("t2"), "codex-1");
    let v = h.view();
    let off = |stop| {
        let account = "claude-1".to_string();
        Some(Do::Select {
            account,
            is_on: false,
            stop,
        })
    };
    let asks = |a: &mut App| {
        choose(a, "Accounts");
        assert_eq!(key(a, SPACE), None);
        let said = page(a, (80, 24));
        assert!(said.contains("Turn Claude 1 off?"), "{said}");
    };
    for (down, answer) in [(0, off(false)), (1, off(true)), (2, None), (5, None)] {
        let mut a = app(v.clone());
        asks(&mut a);
        press(&mut a, &vec![KeyCode::Down; down]);
        assert_eq!(enter(&mut a), answer);
        let said = page(&mut a, (80, 24));
        assert!(!said.contains("Turn Claude 1 off?"), "{said}");
        assert!(said.contains("Claude 1 on"), "{said}");
    }
    let mut a = app(v.clone());
    asks(&mut a);
    let said = rows(&mut a, (110, 32)).join(" ");
    for part in [
        "1 worker is at work on it.",
        "This counts in every project.",
        "The work is kept either way.",
        "Let them finish",
        "Stop them now",
        "Leave it on",
    ] {
        assert!(said.contains(part), "{said}");
    }
    assert_eq!(esc(&mut a), None);
    assert!(page(&mut a, (80, 24)).contains("Claude 1 on"));

    // They end while the owner reads the question: it is gone, and nothing was changed.
    let mut ended = v.clone();
    ended.sessions.retain(|s| s.account != "claude-1");
    key(&mut a, SPACE);
    a.show(ended.clone());
    let said = page(&mut a, (80, 24));
    assert!(said.contains("Claude 1 on"), "{said}");
    assert!(!said.contains("Turn Claude 1 off?"), "{said}");
    // Nobody is asked when nobody is at work on it.
    assert_eq!(key(&mut a, SPACE), off(false));
    // The keeper counts too.
    h.session("w10", None, "claude-1");
    let mut a = app(h.view());
    asks(&mut a);
    let said = page(&mut a, (40, 12));
    let both = "Keeper and 1 worker are at work on it.";
    assert!(said.contains(both), "{said}");
}

/// Removing asks first, with the answer that changes nothing chosen.
#[test]
fn an_account_is_removed_after_a_question() {
    const X: KeyCode = KeyCode::Char('x');
    let mut h = at_rest();
    h.task("t1", "running", "One.");
    h.session("w8", Some("t1"), "claude-1");
    let v = h.view();
    let remove = |id: &str| Some(Do::Remove(id.to_string()));
    let mut a = app(v.clone());
    choose(&mut a, "Accounts");
    press(&mut a, &[KeyCode::Right]);
    assert_eq!(key(&mut a, X), None);
    // Its words are broken into the lines of the tile, between those beside it.
    let inside = |a: &mut App| page(a, (40, 12));
    let said = inside(&mut a);
    let asks = "Remove ChatGPT 1? hx signs it out and forgets it. What runs on it stops in every \
                project. The work is kept. Your account at the vendor stays as it is.";
    assert!(said.contains(asks), "{said}");
    // Those of other goals are not known here.
    assert!(!said.contains("at work"), "{said}");
    assert_eq!(enter(&mut a), None, "Keep it");
    assert!(!inside(&mut a).contains("Remove ChatGPT 1?"));
    key(&mut a, X);
    assert_eq!(esc(&mut a), None);
    assert!(!inside(&mut a).contains("Remove ChatGPT 1?"));
    key(&mut a, X);
    press(&mut a, &[KeyCode::Down]);
    assert_eq!(enter(&mut a), remove("codex-1"));

    // Those at work stop, which is said before.
    press(&mut a, &[KeyCode::Left]);
    assert_eq!(key(&mut a, X), None);
    let said = page(&mut a, (40, 12));
    let stops =
        "1 worker is at work on it. What runs on it stops in every project. The work is kept.";
    assert!(said.contains(stops), "{said}");
    press(&mut a, &[KeyCode::Right]);
    let act = enter(&mut a);
    assert_eq!(act, remove("claude-1"));
    // Meanwhile its tile says what is done, and it cannot be changed.
    a.begin(&act.unwrap());
    let said = page(&mut a, (60, 24));
    let going = "Being removed 5 hours not known yet What runs on it ends first.";
    assert!(said.contains(going), "{said}");
    for code in [SPACE, X, KeyCode::Enter] {
        assert_eq!(key(&mut a, code), None);
    }
    // All else goes on.
    press(&mut a, &[KeyCode::Right]);
    assert_eq!(lifted(&mut a, (80, 24)), "ChatGPT 1");
    assert_eq!(key(&mut a, SPACE), turn("codex-1", false));
    click(&mut a, "Chat");
    a.paste("Use commas");
    assert_eq!(enter(&mut a), Some(Do::Say("Use commas".to_string())));
    a.end(None);
    let mut thinks = v.clone();
    thinks.sessions.push(v.sessions[0].clone());
    thinks.sessions.last_mut().unwrap().state = SessionState::Started;
    a.show(thinks);
    assert_eq!(esc(&mut a), Some(Do::Interrupt));
    click(&mut a, "Accounts");
    // It is on record as begun, then gone.
    let mut going = v.clone();
    let mut one = going.accounts.remove(0);
    (one.selected, one.removal) = (false, Some(Removal::Begun));
    going.others.push(one.clone());
    a.show(going.clone());
    assert!(page(&mut a, (80, 24)).contains("Being removed"));
    let why = "Claude 1 is not removed yet: Its tool could not sign it out.";
    a.removed("claude-1", Some(why.to_string()));
    let said = page(&mut a, (80, 24));
    assert!(said.contains("Not removed yet"), "{said}");
    assert!(said.contains(why), "{said}");
    // It serves nothing until then: only `x`, which tries again without a question.
    press(&mut a, &[KeyCode::Right, KeyCode::Left]);
    let said = page(&mut a, (80, 24));
    assert!(said.contains("arrows choose x tries again a add"), "{said}");
    assert_eq!(key(&mut a, SPACE), None);
    assert_eq!(enter(&mut a), None);
    assert_eq!(key(&mut a, X), remove("claude-1"));
    going.others.clear();
    a.show(going);
    assert!(!page(&mut a, (80, 24)).contains("Claude 1"));

    // The sign-in of this computer stays.
    let mut v = no_goal(&["claude-1"]);
    v.others = vec![here("codex-1")];
    let mut a = app(v);
    choose(&mut a, "Accounts");
    press(&mut a, &[KeyCode::Right]);
    let said = page(&mut a, (80, 24));
    assert!(said.contains("Can be turned off, not removed."), "{said}");
    assert_eq!(key(&mut a, X), None);
    let said = page(&mut a, (80, 24));
    assert!(!said.contains("Remove ChatGPT 1?"), "{said}");
    assert!(
        said.contains("It can be turned off, not removed."),
        "{said}"
    );
}

/// `r` puts a field behind the vendor, and every key is for it until Enter or Esc.
#[test]
fn an_account_gets_a_name() {
    const R: KeyCode = KeyCode::Char('r');
    let rename = |name: &str| {
        let (account, name) = ("claude-1".to_string(), name.to_string());
        Some(Do::Rename { account, name })
    };
    let types = |a: &mut App, words: &str| {
        for c in words.chars() {
            assert_eq!(key(a, KeyCode::Char(c)), None);
        }
    };
    let mut v = no_goal(&["claude-1", "claude-2"]);
    v.others = vec![here("codex-1")];
    let mut a = app(v.clone());
    choose(&mut a, "Accounts");
    assert_eq!(key(&mut a, R), None);
    let said = page(&mut a, (80, 24));
    assert!(said.contains("Claude ▏ Claude 2"), "{said}");
    assert!(said.contains("enter save esc cancel"), "{said}");
    // What these keys do elsewhere they do not do here.
    types(&mut a, "  x a1");
    for code in [KeyCode::Tab, KeyCode::Right, KeyCode::Down, KeyCode::Delete] {
        assert_eq!(key(&mut a, code), None);
    }
    let said = page(&mut a, (80, 24));
    assert!(said.contains("Claude x a1▏ Claude 2"), "{said}");
    // What is behind it cannot be pressed either.
    assert_eq!(click(&mut a, "ChatGPT 1"), None);
    assert!(page(&mut a, (80, 24)).contains("Claude x a1▏"));
    press(&mut a, &[KeyCode::Backspace; 9]);
    types(&mut a, "work ");
    assert_eq!(click(&mut a, "enter save"), rename("work"));

    // It is there at once, everywhere, and its tool is asked whose it is.
    a.to_ask();
    a.show_address("claude-1", None);
    assert!(a.to_ask().is_empty());
    a.renamed("claude-1", "work".to_string());
    assert_eq!(a.to_ask()[0].id, "claude-1");
    assert!(page(&mut a, (80, 24)).contains("Claude work on"));
    // Esc leaves it, and so does the same name once more.
    key(&mut a, R);
    types(&mut a, "er");
    assert_eq!(esc(&mut a), None);
    assert!(page(&mut a, (80, 24)).contains("Claude work on"));
    key(&mut a, R);
    assert_eq!(enter(&mut a), None);
    // None gives the number back.
    key(&mut a, R);
    press(&mut a, &[KeyCode::Backspace; 4]);
    assert_eq!(enter(&mut a), rename(""));
    a.renamed("claude-1", String::new());
    assert!(page(&mut a, (80, 24)).contains("Claude 1 on"));

    // A paste goes into it, as one line and as much as fits. Wide letters take two cells.
    for (pasted, kept) in [
        (" my\r\nown \u{1b}  one ", "my own one"),
        ("0123456789abcdef", "0123456789ab"),
        ("日本語テストです", "日本語テスト"),
    ] {
        key(&mut a, R);
        assert_eq!(a.paste(pasted), None);
        assert_eq!(enter(&mut a), rename(kept), "{pasted:?}");
    }
    assert_eq!(a.composer.text(), "");

    // The sign-in of this computer has one too, and the free tile none.
    click(&mut a, "ChatGPT 1");
    key(&mut a, R);
    assert!(page(&mut a, (80, 24)).contains("ChatGPT ▏"));
    esc(&mut a);
    press(&mut a, &[KeyCode::Char('a'), R]);
    assert!(!page(&mut a, (80, 24)).contains('▏'));

    // Another part of the window closes it, and so does the end of the account.
    let mut v = at_rest().view();
    let mut a = app(v.clone());
    choose(&mut a, "Accounts");
    key(&mut a, R);
    click(&mut a, "Chat ");
    click(&mut a, "Accounts");
    assert!(!page(&mut a, (80, 24)).contains('▏'));
    key(&mut a, R);
    v.accounts[0].removal = Some(Removal::Begun);
    a.show(v);
    assert!(!page(&mut a, (80, 24)).contains('▏'));
    assert_eq!(key(&mut a, R), None);
    assert!(!page(&mut a, (80, 24)).contains('▏'));
}

/// The records go on being read while a name is typed.
#[test]
fn the_field_of_a_name_stays_with_its_account() {
    const R: KeyCode = KeyCode::Char('r');
    let both = no_goal(&["claude-1", "claude-2"]);
    let mut a = app(no_goal(&["claude-1"]));
    choose(&mut a, "Accounts");
    // The view with the new account comes after the field was opened.
    a.connected(&both.accounts[1]);
    key(&mut a, R);
    a.show(both.clone());
    let said = page(&mut a, (80, 24));
    assert!(said.contains("Claude ▏ Claude 2"), "{said}");
    esc(&mut a);
    a.show(both.clone());
    assert_eq!(lifted(&mut a, (80, 24)), "Claude 2");
}

/// The name that it had before comes back while the field is open.
#[test]
fn enter_on_a_field_that_nobody_touched_takes_no_name_away() {
    let both = no_goal(&["claude-1", "claude-2"]);
    let mut a = app(both.clone());
    choose(&mut a, "Accounts");
    key(&mut a, KeyCode::Char('r'));
    let mut v = both;
    v.accounts[0] = example::named(v.accounts[0].clone(), "work");
    a.show(v);
    assert_eq!(enter(&mut a), None);
    assert!(page(&mut a, (80, 24)).contains("Claude work on"));
}

fn named(id: &str, name: &str) -> Account {
    example::named(example::account(id, Some(0.4)), name)
}

/// The page of the keeper shows no address.
#[test]
fn the_number_tells_two_keepers_with_one_name_apart() {
    let mut v = no_goal(&["codex-1"]);
    v.accounts
        .extend(["claude-1", "claude-2"].map(|id| named(id, "work")));
    v.keeper = Some("claude-2/big".to_string());
    let mut a = app(v.clone());
    let said = words(&mut a);
    assert!(said.contains("keeper: Claude work (2), big."), "{said}");
    choose(&mut a, "Keeper");
    assert!(words(&mut a).contains("Account ‹ Claude work (2) ›"));
    press(&mut a, &[KeyCode::Left]);
    assert!(words(&mut a).contains("Account ‹ Claude work (1) ›"));
    v.accounts[1].name = None;
    a.show(v);
    assert!(words(&mut a).contains("Account ‹ Claude 1 ›"));
}

/// Long names can differ only at their end. The answers stay in sight.
#[test]
fn a_question_says_the_whole_name() {
    for id in ["claude-1", "codex-1", "agy-1"] {
        for size in [(160, 44), (104, 24), (80, 24), (60, 20), (40, 12)] {
            let mut v = no_goal(&["claude-9", "codex-9"]);
            v.accounts.insert(1, named(id, "work mail 12"));
            let mut a = app(v);
            choose(&mut a, "Accounts");
            click(&mut a, "work ");
            key(&mut a, KeyCode::Char('x'));
            let all = rows(&mut a, size);
            let (x, y) = place_of(&all, "Remove ");
            let beside = |row: &String| row.chars().skip(x).take(34).collect::<String>();
            let title: String = all[y..y + 2].iter().map(beside).collect();
            assert!(title.contains("12?"), "{id} {size:?} {all:#?}");
            assert!(all.join(" ").contains("Remove it"), "{size:?} {all:#?}");
        }
    }
}

#[test]
fn a_long_name_does_not_cut_how_much_is_left() {
    let mut h = at_rest();
    h.task("t1", "running", "One.");
    let mut v = h.view();
    v.accounts = vec![named("agy-1", "0123456789ab")];
    let said = page(&mut app(v), (40, 12));
    assert!(said.contains("0123456789ab 5h 60 % left"), "{said}");
}

/// Wherever the window names an account. One that is gone has its number, and so has every other.
#[test]
fn the_name_of_an_account_stands_everywhere() {
    let mut h = at_rest();
    h.session_ended("w8", "keeper", "codex-7", serde_json::json!({}));
    h.task("t1", "running", "One.");
    h.session("w9", Some("t1"), "claude-1");
    let mut v = h.view();
    let mut a = app(v.clone());
    more(&mut a);
    assert!(rows(&mut a, (160, 44)).join(" ").contains("Claude 1"));
    v.accounts[0] = example::named(v.accounts[0].clone(), "work");
    // The lines of what is over were drawn already.
    a.show(v.clone());
    for tab in 0..2 {
        press(&mut a, &vec![KeyCode::Tab; tab]);
        let said = rows(&mut a, (160, 44)).join(" ");
        assert!(said.contains("Claude work"), "{said}");
        assert!(!said.contains("Claude 1"), "{said}");
        assert!(tab > 0 || said.contains("ChatGPT 7 worked"), "{said}");
    }
    v.keeper = Some("claude-1/big".to_string());
    v.accounts[0].signed_in = false;
    let v = cut_off(v);
    let says = sentence(&v, Utc::now());
    assert!(says.contains("Claude work is signed out."), "{says}");
    let mut a = app(v);
    click(&mut a, "Settings");
    assert!(words(&mut a).contains("Claude work, big"));
    choose(&mut a, "Accounts");
    press(&mut a, &[KeyCode::Char('x')]);
    let said = page(&mut a, (80, 24));
    assert!(said.contains("Remove Claude work?"), "{said}");
    // It is said with its name also when its record is gone by then.
    a.begin(&Do::Remove("claude-1".to_string()));
    a.show(no_goal(&["codex-1"]));
    a.removed("claude-1", None);
    assert!(words(&mut a).contains("Claude work is removed."));
}

/// Another account can get the number, and what was known of the one before is not its own.
#[test]
fn a_number_that_is_used_again_has_no_address_of_before() {
    let mut v = no_goal(&["claude-1"]);
    v.accounts[0].signed_in_at = Some(Utc::now() - TimeDelta::hours(1));
    let mut a = app(v.clone());
    choose(&mut a, "Accounts");
    a.to_ask();
    a.show_address("claude-1", Some("me@home.example".into()));
    a.show(v.clone());
    assert!(words(&mut a).contains("me@home.example"));
    v.accounts[0].signed_in_at = Some(Utc::now());
    a.show(v);
    assert!(!words(&mut a).contains("me@home.example"));
    assert_eq!(a.to_ask().len(), 1);
}

/// The last account can be turned off or removed during a goal: the owner still reads the talk,
/// writes and stops.
#[test]
fn the_parts_stay_when_no_account_is_on() {
    let mut h = at_rest();
    h.task("t1", "running", "One.");
    h.session("w8", Some("t1"), "claude-1");
    let mut v = h.view();
    v.accounts.truncate(1);
    let mut a = app(v.clone());
    choose(&mut a, "Accounts");
    key(&mut a, SPACE);
    let act = enter(&mut a);
    carried_out(&mut a, act);
    let mut off = v.clone();
    off.others = take(&mut off.accounts);
    off.others[0].selected = false;
    let mut removed = v.clone();
    removed.accounts.clear();
    for view in [off, removed] {
        choose(&mut a, "Accounts");
        a.show(view.clone());
        let said = page(&mut a, (80, 24));
        assert!(said.starts_with("Chat Workers 1 "), "{said}");
        assert!(said.contains("esc back"), "{said}");
        press(&mut a, &[KeyCode::Esc]);
        assert!(words(&mut a).contains("1 worker is on it."));
        a.show(view.clone());
        a.paste("Go on");
        assert_eq!(enter(&mut a), Some(Do::Say("Go on".to_string())));
        a.end(None);
        click(&mut a, "Accounts");
        press(&mut a, &[KeyCode::Tab]);
        assert!(settings(&mut a).contains(&"Stop".to_string()));
        // A window that opens now begins with the talk too.
        let mut rest = view;
        rest.sessions.pop();
        assert!(words(&mut app(rest)).contains("No account is on."));
    }
}

/// An account that is found above what is chosen does not take its place under the finger.
#[test]
fn accounts_that_are_found_come_first() {
    let mut found = no_goal(&[]);
    found.others = vec![here("claude-1")];
    let mut a = app(no_goal(&[]));
    a.show_looking(true);
    page(&mut a, (80, 24));
    a.show(found.clone());
    assert_eq!(lifted(&mut a, (80, 24)), "Claude 1", "the first one");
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
    assert!(page(&mut a, (80, 24)).contains("Signed out"));
    let sign_in = Do::SignIn {
        vendor: ProviderKind::Claude,
        account: Some("claude-1".into()),
    };
    assert_eq!(enter(&mut a), Some(sign_in));
    // One that is not wanted needs no sign-in.
    let act = key(&mut a, SPACE);
    assert_eq!(act, turn("claude-1", false));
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
    assert!(words(&mut a).contains("Keeper Claude, old, high"));
    esc(&mut a);
    let said = words(&mut a);
    assert!(said.contains("keeper: Claude, old, high."), "{said}");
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
    assert!(words(&mut a).contains("Keeper Claude, old, high"));
    // An account that is not on any more is still said to be the one.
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
    let said = page(&mut a, (80, 24));
    assert!(said.contains("5 hours not known yet"), "{said}");
    assert!(!said.contains(['%', '▀', '▄']), "{said}");
    // The other limit goes on.
    let window = |used, resets_at| Window { used, resets_at };
    v.accounts[0].limits.windows = [
        (FIVE_HOURS.to_string(), window(0.9, over)),
        (WEEK.to_string(), window(0.5, None)),
    ]
    .into();
    a.show(v);
    let said = words(&mut a);
    assert!(said.contains("5 hours not known yet"), "{said}");
    assert!(said.contains("Week 50 % left"), "{said}");
    assert!(!said.contains("10 %"), "{said}");
    assert!(!said.contains("no limit"), "{said}");
}

/// Whose an account is and how much of it is left, as its tool says it.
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
    assert!(said.contains("checking…"), "{said}");

    a.show_address("claude-1", Some("me@home.example".into()));
    a.show_address("codex-1", None);
    let said = words(&mut a);
    // An hx from before noted one limit and not which: it is there once, and it says so.
    assert!(said.contains("5h or week 50 % left"), "{said}");
    assert!(said.contains("not known which"), "{said}");
    assert!(said.contains("me@home.example"), "{said}");
    assert!(said.contains("not known yet") && !said.contains("checking…"));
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

/// The name in the tile that is raised: what is chosen.
fn lifted(a: &mut App, (w, h): (u16, u16)) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| a.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let is_chosen = |x, y| {
        let cell = &buf[(x, y)];
        cell.bg == RAISED && cell.modifier.contains(Modifier::BOLD)
    };
    let row = |y| {
        let cells = (0..w).filter(|x| is_chosen(*x, y));
        cells.map(|x| buf[(x, y)].symbol()).collect::<String>()
    };
    let first = (1..h).map(row).find(|r| !r.trim().is_empty());
    first.unwrap_or_default().trim().to_string()
}

fn scene(name: &str) -> App {
    let mut all = scenes().into_iter();
    all.find(|(n, _)| *n == name).unwrap().1
}

/// The arrows lead from tile to tile as they stand, in every form of the page and for any number of
/// accounts, and the chosen one is always in sight.
#[test]
fn moving_through_the_accounts_shows_each() {
    let ids: Vec<String> = (1..=20).map(|n| format!("claude-{n}")).collect();
    let name = |i: usize, all: usize| match i == all {
        true => "Add an account".to_string(),
        false => format!("Claude {}", i + 1),
    };
    for size in &SIZES[..SIZES.len() - 1] {
        let across = match size.0 {
            76.. => 3,
            50.. => 2,
            _ => 1,
        };
        for all in 1..=20 {
            let ids: Vec<&str> = ids[..all].iter().map(String::as_str).collect();
            let mut a = asked(no_goal(&ids));
            let is_at = |a: &mut App, i: usize| {
                let chosen = lifted(a, *size);
                assert_eq!(chosen, name(i, all), "{all} at {size:?}");
            };
            for i in 0..=all {
                is_at(&mut a, i);
                press(&mut a, &[KeyCode::Right]);
            }
            for i in (0..all).rev() {
                press(&mut a, &[KeyCode::Left]);
                is_at(&mut a, i);
            }
            press(&mut a, &[KeyCode::Left]);
            is_at(&mut a, 0);
            // Down to the last row, which may be shorter than the others, and up again.
            let mut at = 0;
            while at / across < all / across {
                press(&mut a, &[KeyCode::Down]);
                at = (at + across).min(all);
                is_at(&mut a, at);
            }
            while at >= across {
                press(&mut a, &[KeyCode::Up]);
                at -= across;
                is_at(&mut a, at);
            }
        }
    }
    // In a small window what is said about it scrolls, and the next one begins at its start.
    let mut a = scene("accounts-odd");
    let start = rows(&mut a, (40, 12));
    press(&mut a, &[KeyCode::PageDown]);
    assert_ne!(rows(&mut a, (40, 12)), start);
    press(&mut a, &[KeyCode::Down, KeyCode::Up]);
    assert_eq!(rows(&mut a, (40, 12)), start);
}

/// How often a number stands on the screen in large signs with `LEFT` after it.
fn large_ones(all: &[String]) -> usize {
    let left = "█▄▄ █▄▄ █    █";
    all.iter().map(|r| r.matches(left).count()).sum()
}

/// The owner: "show all usages at once".
#[test]
fn how_much_is_left_of_every_account_is_in_sight_at_once() {
    let five = [39, 80, 47, 100, 91, 18, 24, 0, 64];
    let eight = [56, 8, 73, 32, 95, 88];
    for (name, numbers, least) in [
        ("accounts-many", five.to_vec(), (60, 24)),
        ("accounts-eight", [&five[..], &eight].concat(), (80, 24)),
    ] {
        let mut a = scene(name);
        for size in [(80, 24), least] {
            let all = rows(&mut a, size).join("\n");
            for n in &numbers {
                assert!(
                    all.contains(&format!(" {n} % left")),
                    "{n} at {size:?}: {all}"
                );
            }
            assert!(all.contains("no limit"), "{all}");
        }
        // Here the first number of each is large. One is a red field, and one has no 5 hours.
        let all = rows(&mut a, (160, 44));
        let accounts = if name == "accounts-many" { 5 } else { 8 };
        let large = large_ones(&all);
        assert_eq!(large, accounts - 1, "{all:#?}");
        let small = all.iter().map(|r| r.matches(" % left").count());
        assert_eq!(small.sum::<usize>(), accounts, "the week of each: {all:#?}");
    }
    // A week that is nearly used up weighs more than others: it has a thicker bar.
    let mut a = scene("accounts-eight");
    for size in [(160, 44), (80, 24)] {
        let all = rows(&mut a, size);
        let under = |words: &str| {
            let y = all.iter().position(|r| r.contains(words)).unwrap();
            let end = all[y].split(words).next().unwrap().chars().count() + 1;
            let end = all[y + 1].chars().take(end + 1).last();
            end.unwrap()
        };
        assert_eq!(under(" 8 % left"), '▄', "{size:?}: {all:#?}");
        assert_eq!(under(" 80 % left"), '━', "{size:?}: {all:#?}");
    }
}

/// The owner: "understand in a ms if 10% means 10% left or 10% used".
#[test]
fn every_number_says_that_it_is_left() {
    for (name, mut a) in scenes() {
        let is_ours = |name: &str| name.starts_with("accounts") || name.starts_with("work");
        if !is_ours(name) {
            continue;
        }
        for size in SIZES {
            let all = rows(&mut a, size);
            // Beside the talk in little room the heading says it for all of them.
            let has_heading = all.iter().any(|r| r.trim_end().ends_with("│  Left"));
            for row in &all {
                let signs = row.matches('%').count();
                let left = row.matches("% left").count();
                let is_said = signs == left || has_heading && row.contains(" week ");
                assert!(is_said, "{name} at {size:?}: {row}");
            }
        }
    }
}

/// The owner: "it means I have a x20 sub with no 5h limit". The week takes its place then, and it is
/// said once. While nothing is known of the week it is still known that there are no 5 hours.
#[test]
fn a_plan_without_5_hours_says_so_and_its_week_stands_as_any_other() {
    let week = example::used("claude-1", None, Some((0.53, 7200)));
    let unread = account("claude-1", None);
    for (a, says) in [(week, "47 % left"), (unread, "not known yet")] {
        let mut a = app(View {
            accounts: vec![example::no_five_hours(a)],
            ..View::default()
        });
        choose(&mut a, "Accounts");
        for size in [(160, 44), (110, 32), (80, 24), (60, 20), (40, 12)] {
            let all = rows(&mut a, size).join("\n");
            assert_eq!(all.matches("Week  ").count(), 1, "{size:?}: {all}");
            assert_eq!(all.matches("5 hours").count(), 1, "{size:?}: {all}");
            assert_eq!(all.matches("no limit").count(), 1, "{size:?}: {all}");
            assert!(all.contains(says), "{size:?}: {all}");
            let bars = rows(&mut a, size)
                .iter()
                .filter(|r| r.contains("━━━━━━━━") || r.contains("────────"))
                .count();
            let expected = usize::from(says == "47 % left");
            assert_eq!(bars, expected, "a bar only for a number, {size:?}: {all}");
            assert_eq!(large_ones(&rows(&mut a, size)), 0, "{size:?}: {all}");
        }
    }
}

/// Within a day a limit says how long that is, also a week and after midnight: neither its day nor a
/// time alone would tell. One that is used up says until when.
#[test]
fn a_limit_that_starts_again_within_a_day_says_how_long_that_is() {
    let mut a = scene("accounts-many");
    for size in [(160, 44), (110, 32), (80, 24)] {
        let all = rows(&mut a, size);
        let words = all.iter().flat_map(|r| r.split_whitespace());
        let times = words.map(|w| w.trim_end_matches(','));
        let times = times.filter(|w| w.len() == 5 && w.as_bytes()[2] == b':');
        assert_eq!(times.count(), 1, "{size:?}: {all:#?}");
        let all = all.join(" ");
        for left in ["resets in 45m", "resets in 22h", "Used up until "] {
            assert!(all.contains(left), "{size:?}: {all}");
        }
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
    let until = Utc::now() + TimeDelta::hours(3);
    let mut shut = |model: &str, why: &str| {
        let why = why.to_string();
        let of = one.limits.closed.entry(model.to_string());
        of.or_insert(Closed { until, why });
    };
    shut("sonnet", "limit reached");
    shut("", FAILED_LAST);
    let mut a = app(View {
        accounts: vec![one],
        ..View::default()
    });
    choose(&mut a, "Accounts");
    all.insert("one-model", a);
    let note = "Agents have full access to this computer.";
    for (name, says) in [
        (
            "accounts-odd",
            vec!["me@home.example", "resets in", "1 worker"],
        ),
        ("accounts-full", vec!["Used up until", "me@work.example"]),
        ("accounts-unnamed", vec!["22 % left", "not known which"]),
        ("accounts-out", vec!["Signed out", "sign in"]),
        ("accounts-off", vec![note]),
        (
            "accounts-paid",
            vec!["Paid usage is on. I stop at 10 % left."],
        ),
        (
            "accounts-stopped",
            vec!["Stopped at 10 % left until", "so that nothing is billed."],
        ),
        (
            "accounts-here",
            vec!["Can be turned off, not removed.", note],
        ),
        ("accounts-going", vec!["Not removed yet", "x tries again."]),
        ("accounts-add", vec![note]),
        (
            "one-model",
            vec![
                "opus: 58 % left.",
                "Used up with sonnet until",
                "Not used until",
                "failed.",
            ],
        ),
    ] {
        let a = all.get_mut(name).unwrap();
        for size in &SIZES[..SIZES.len() - 1] {
            let mut seen: Vec<String> = Vec::new();
            for _ in 0..12 {
                // Without the arrows and the bar at the right, a sentence can be read over its lines.
                let lines = rows(a, *size);
                for line in &lines {
                    let line = line.trim_matches(['┃', '│', '·', ' ']);
                    let line: Vec<&str> = line.split_whitespace().collect();
                    let line = line.join(" ");
                    if !line.contains(" choose ") && !seen.contains(&line) {
                        seen.push(line);
                    }
                }
                press(a, &[KeyCode::PageDown]);
            }
            press(a, &[KeyCode::Home]);
            let seen = seen.join(" ").replace("  ", " ");
            for words in &says {
                // Large signs are no words, and the time stands in another form there.
                let is_there = match *words {
                    "22 % left" => seen.contains(words) || large_ones(&rows(a, *size)) > 0,
                    "Used up until" => seen.contains(words),
                    "not known which" => {
                        seen.contains(words) || seen.contains("It is not known which limit")
                    }
                    words => seen.contains(words),
                };
                assert!(is_there, "{name} at {size:?}: no {words:?} in {seen}");
            }
        }
    }
}

/// A press on a tile chooses it. The switch, the keys and the answers do what they say at once.
#[test]
fn the_accounts_can_be_used_with_the_mouse_alone() {
    let mut v = no_goal(&["claude-1", "claude-2"]);
    v.others = vec![here("codex-1")];
    let mut a = asked(v.clone());
    assert!(words(&mut a).contains("Which accounts may I use?"));

    // On the name, or anywhere else in its tile.
    assert_eq!(click(&mut a, "ChatGPT 1"), None);
    assert_eq!(lifted(&mut a, (80, 24)), "ChatGPT 1");
    assert_eq!(click_after(&mut a, "Claude 2", 5), None);
    assert_eq!(lifted(&mut a, (80, 24)), "Claude 2");
    // The switch of one that is not chosen, the key beside it, and the key at the foot.
    let act = click(&mut a, " off");
    assert_eq!(act, turn("codex-1", true));
    carried_out(&mut a, act);
    assert_eq!(lifted(&mut a, (80, 24)), "ChatGPT 1");
    let act = click(&mut a, "space");
    assert_eq!(act, turn("codex-1", false));
    carried_out(&mut a, act);
    assert_eq!(click(&mut a, "space turn on"), turn("codex-1", true));
    assert_eq!(click(&mut a, " on"), turn("claude-1", false));

    // The free tile, and in it a vendor.
    assert_eq!(click(&mut a, "+ Add an account"), None);
    let sign_in = |vendor| {
        let account = None;
        Some(Do::SignIn { vendor, account })
    };
    assert_eq!(click(&mut a, "+ ChatGPT"), sign_in(ProviderKind::Codex));
    click(&mut a, "Claude 1");
    assert_eq!(click(&mut a, "a add"), None);
    let opens = click(&mut a, "enter opens its sign-in");
    assert_eq!(opens, sign_in(ProviderKind::Claude));

    // The question before it is removed. What is behind it cannot be pressed.
    click(&mut a, "Claude 2");
    assert_eq!(click(&mut a, "x remove"), None);
    assert_eq!(click(&mut a, "ChatGPT 1"), None);
    assert!(words(&mut a).contains("Remove Claude 2?"));
    assert_eq!(click(&mut a, "Keep it"), None);
    assert!(!words(&mut a).contains("Remove Claude 2?"));
    click(&mut a, "x remove");
    let remove = Some(Do::Remove("claude-2".to_string()));
    assert_eq!(click(&mut a, "Remove it"), remove);
    click(&mut a, "enter go on");
    assert!(words(&mut a).contains(FIRST_WORDS));

    // The question about those at work.
    let mut h = at_rest();
    h.task("t1", "running", "One.");
    h.session("w8", Some("t1"), "claude-1");
    let mut a = app(h.view());
    click(&mut a, "Accounts");
    assert_eq!(click(&mut a, " on"), None);
    assert_eq!(click(&mut a, "Chat "), None, "it is behind the question");
    let stop = Do::Select {
        account: "claude-1".to_string(),
        is_on: false,
        stop: true,
    };
    assert_eq!(click(&mut a, "Stop them now"), Some(stop));

    // Without any account a press on a vendor opens its sign-in.
    let mut a = app(no_goal(&[]));
    assert_eq!(click(&mut a, "Antigravity"), sign_in(ProviderKind::Agy));
}

/// Beside the talk each account has its limits under its name, each number in the colour of how much
/// is left.
#[test]
fn the_sidebar_has_a_bar_for_each_limit() {
    let side = |name: &str, (w, h): (u16, u16)| {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut a = scene(name);
        term.draw(|f| a.draw(f)).unwrap();
        let buf = term.backend().buffer().clone();
        let row = |y| (w - 36..w).map(|x| buf[(x, y)].symbol()).collect();
        let side: Vec<String> = (0..h).map(row).collect();
        // How much of a bar is left is only a colour.
        let text = side.join(" ").replace(['●', '━', '▄'], " ");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        (buf, side, text)
    };
    let (buf, all, text) = side("work-many", (160, 44));
    let left = "Claude 1 5 hours 39 % left Week 80 % left Claude 2 5 hours no limit Week 47 % left ChatGPT 1 \
                5 hours 100 % left Week 91 % left ChatGPT 2 off 5 hours 18 % left Week 24 % left \
                Antigravity 1 5 hours Used up until ";
    assert!(text.contains(left), "{text}");
    // A week has the thinner bar, also where the plan has no 5 hours.
    for (words, bar) in [("39 % left", '▄'), ("80 % left", '━'), ("47 % left", '━')] {
        let row = all.iter().find(|r| r.contains(words)).unwrap();
        assert!(row.contains(bar), "{row}");
    }
    let tone = |words: &str| {
        let y = all.iter().position(|r| r.contains(words)).unwrap();
        let x = all[y].split(words).next().unwrap().chars().count();
        buf[(124 + x as u16, y as u16)].fg
    };
    for (words, used) in [("39 %", 0.61), ("47 %", 0.53), ("64 %", 0.36)] {
        assert_eq!(tone(words), heat_ink(used), "{words}");
    }
    assert_ne!(
        tone("18 %"),
        heat_ink(0.82),
        "one that is off has no colour"
    );

    let (_, _, text) = side("work-odd", (160, 44));
    let odd = "ChatGPT 1 5h or week 22 % left ChatGPT 2 signed out Antigravity 1 off \
               5 hours not known Week not known Antigravity 2 off";
    assert!(text.contains(odd), "{text}");
    assert!(!text.contains("Antigravity 3"), "it is on its way out");
    // One that hx stopped before it is billed has one quiet word, and only then.
    let (_, _, text) = side("work-paid", (160, 44));
    for beside in [
        "Claude 1 5 hours",
        "Claude 2 stopped 5 hours",
        "ChatGPT 2 5 hours",
    ] {
        assert!(text.contains(beside), "{text}");
    }
    // Where there is little room, one account on a line.
    let (_, _, text) = side("work-eight", (120, 30));
    let low = "Left Claude 1 5h 39 % week 80 % Claude 2 week 47 % Claude 3 5h 56 % week 8 % \
               ChatGPT 1 5h 100 % week 91 %";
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

/// Two places at once: what stood in the field before each of them comes back at the end.
#[test]
fn going_back_twice_loses_nothing_that_was_typed() {
    let mut h = at_rest();
    h.message("n1", "owner", "First.", None);
    h.message("n2", "owner", "Second.", None);
    let failed = || Some("No answer yet. Try once more.".to_string());
    for (failed, before) in [
        (None, "Old draft.\nNew draft."),
        (failed(), "Old draft.\nSecond.\nNew draft."),
    ] {
        let mut a = app(h.view());
        let back = |a: &mut App, typed: &str, ups: usize| {
            a.paste(typed);
            press(a, &[KeyCode::Esc; 2]);
            press(a, &vec![KeyCode::Up; ups]);
            press(a, &[KeyCode::Enter; 2]);
        };
        back(&mut a, "Old draft.", 1);
        let act = enter(&mut a).unwrap();
        assert_eq!(act, Do::SayInstead("n2".into(), "Second.".into()));
        a.begin(&act);
        back(&mut a, "New draft.", 2);
        a.end(failed);
        assert_eq!(a.composer.text(), "First.");
        esc(&mut a);
        assert_eq!(a.composer.text(), before);
    }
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
    git.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_DIR");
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
    assert!(one.ends_with("), so without é.py."), "{one}");
    for name in ["a", "b", "c"] {
        std::fs::write(shop.join(name), "").unwrap();
    }
    let before = files(&shop);
    let many = start_line(&shop);
    let more = "), so without a, b, c, ...";
    assert!(many.ends_with(more), "{many}");
    assert_eq!(files(&shop), before, "the owner's folder is only read");

    // What the repository ignores is not in its commit: the work would start from the files.
    std::fs::write(shop.join(".gitignore"), "own/\n").unwrap();
    std::fs::create_dir(shop.join("own")).unwrap();
    let own = start_line(&shop.join("own"));
    assert!(own.starts_with("In own. No commit here"), "{own}");
}

#[test]
fn a_session_that_gets_no_answer_says_so_in_the_place_of_what_it_does() {
    let mut h = at_rest();
    h.task("t2", "running", "Paint it.");
    h.session("w2", None, "claude-1");
    h.session("w3", Some("t2"), "codex-1");
    let does_it = does("1", "Bash", json!({"command": "make all"}));
    let mut keeper = vec![
        does_it,
        did("1", "", false, json!(null)),
        json!({"type": "system", "subtype": "api_retry", "attempt": 54, "error": "unknown"}),
    ];
    // Nothing came before it.
    let worker = json!({"type": "error", "message": "Reconnecting... 4/5 (timeout)"});
    h.stream("w2", &keeper);
    h.stream("w3", &[worker]);
    let mut a = app(h.view());
    let said = words(&mut a);
    let line = "● At work: 1 command ⎿ Retrying, try 54";
    assert!(said.contains(line), "{said}");
    let beside = rows(&mut a, (120, 30)).join("\n");
    assert!(beside.contains("ChatGPT 1 · Retrying, try 4"), "{beside}");
    more(&mut a);
    assert!(words(&mut a).contains("● Retrying, try 54"));
    click(&mut a, "Workers");
    let said = words(&mut a);
    assert!(said.contains("● Retrying, try 4"), "{said}");

    // The next thing that comes takes its place.
    keeper.push(says("a", "It is built.", 10, 0));
    h.stream("w2", &keeper);
    let said = words(&mut app(h.view()));
    let line = "● At work: 1 command ⎿ It is built.";
    assert!(said.contains(line), "{said}");
}

/// They write because nothing comes, and still see why.
#[test]
fn a_keeper_that_gets_no_answer_says_so_under_what_the_owner_wrote_last() {
    let mut h = at_rest();
    h.session("w2", None, "claude-1");
    let retry = json!({"type": "system", "subtype": "api_retry", "attempt": 54});
    h.stream("w2", &[says("a", "I look.", 10, 0), retry]);
    h.message("n1", "owner", "Are you there?", None);
    let mut a = app(h.view());
    let said = words(&mut a);
    let after = "› Are you there? ● At work ⎿ Retrying, try 54";
    assert!(said.contains(after), "{said}");
    more(&mut a);
    let said = words(&mut a);
    assert!(
        said.contains("› Are you there? ● Retrying, try 54"),
        "{said}"
    );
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
    let mut v = h.view();
    v.sessions.last_mut().unwrap().words = Some(STOPPED_EARLY.to_string());
    let said = words(&mut app(v));
    assert!(
        said.contains(&format!("⎿ I stopped it: {STOPPED_EARLY}.")),
        "{said}"
    );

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
    // A question that is left without an answer changes nothing.
    click(&mut a, "Accounts");
    press(&mut a, &[KeyCode::Right]);
    key(&mut a, SPACE);
    assert!(words(&mut a).contains("Turn ChatGPT 1 off?"));
    assert_eq!(esc(&mut a), None);
    assert!(!words(&mut a).contains("Turn ChatGPT 1 off?"));
    click(&mut a, "Chat");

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
    assert!(words(&mut a).contains(FIRST_WORDS));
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

/// The owner: "we should have a placeholder for it, so we know we can ask that to the keeper".
#[test]
fn where_the_dashboard_will_be_the_owner_can_ask_for_one() {
    let mut h = at_rest();
    let asks = "Build me a dashboard: a web page that shows how it is going. Keep it up to date.";
    for from in ["Chat", "Workers", "Accounts", "Settings"] {
        let mut a = app(h.view());
        click(&mut a, from);
        assert_eq!(click(&mut a, "+ Dashboard"), None, "{from}");
        // The words are there to change, and a second press adds nothing.
        click(&mut a, "+ Dashboard");
        assert_eq!(words(&mut a).matches("Build me a dashboard").count(), 1);
        assert_eq!(enter(&mut a), Some(Do::Say(asks.to_string())), "{from}");
    }
    let mut a = app(h.view());
    assert_eq!(choose(&mut a, "Ask for a dashboard"), None);
    assert_eq!(enter(&mut a), Some(Do::Say(asks.to_string())));
    // What was begun stays.
    let mut a = app(h.view());
    a.paste("Go on.");
    click(&mut a, "+ Dashboard");
    assert_eq!(enter(&mut a), Some(Do::Say(format!("Go on.\n{asks}"))));
    // Nobody would build it, or there is one.
    let mut v = h.view();
    v.stopped = true;
    let is_offered = |v: View| {
        let mut a = app(v);
        click(&mut a, "Settings");
        let said = words(&mut a);
        said.contains("+ Dashboard") || said.contains("Ask for a dashboard")
    };
    assert!(is_offered(h.view()));
    assert!(!is_offered(v));
    h.page("o1");
    let mut v = h.view();
    assert!(!is_offered(v.clone()));
    v.port = None;
    assert!(!is_offered(v), "it begins in a moment");
}

/// The parts are tabs: every one can be pressed on all of its lines, the one in front has its whole
/// name and a light under it, and the dashboard has one place and not two.
#[test]
fn the_tabs_stand_in_every_window() {
    let names = ["Chat", "Workers", "Accounts", "Settings"];
    for name in ["work-many", "work-eight", "page", "page-trouble", "stopped"] {
        let mut a = scene(name);
        for w in (40..=200).step_by(9).chain([80, 103, 104, 120]) {
            for h in [12, 19, 20, 30, 31, 44, 60] {
                for (i, tab) in names.into_iter().enumerate() {
                    let all = rows(&mut a, (w, h));
                    let what = format!("{name}, {tab} at {w}x{h}: {all:#?}");
                    let bar = if h > 30 { 3 } else { 1 + usize::from(h > 19) };
                    let (x, y) = place_of(&all[..bar], tab);
                    assert_eq!(y, (bar - 1) / 2, "{what}");
                    if bar > 1 {
                        let light = all[bar - 1].chars().nth(x);
                        assert_eq!(light, Some('▀'), "{what}");
                    }
                    let has_side = i == 0 && w >= 104;
                    let head = if has_side { h.into() } else { bar };
                    let places = all[..head].join(" ").matches("Dashboard").count();
                    assert!(places <= 1, "{what}");
                    if w >= 80 {
                        assert_eq!(places == 1, name != "stopped", "{what}");
                    }
                    // Where it says how to change the part, the foot does not.
                    let all = all.join(" ");
                    let hints = [all.contains("tab next page"), all.contains("previous")];
                    assert!(
                        hints != [true; 2] && (i > 0 || hints != [false; 2]),
                        "{what}"
                    );
                    press(&mut a, &[KeyCode::Tab]);
                }
            }
        }
    }
    let mut a = scene("work-many");
    for size in [(160, 44), (80, 24), (60, 20), (40, 12)] {
        for y in 0..3 {
            for tab in ["Settings", "Accounts", "Workers", "Chat"] {
                let all = rows(&mut a, size);
                let bar = if size.1 > 30 {
                    3
                } else {
                    1 + usize::from(size.1 > 19)
                };
                let word = if size.0 == 40 { &tab[..3] } else { tab };
                let word = if tab == "Accounts" { "Acc" } else { word };
                let (x, _) = place_of(&all[..bar], word);
                assert_eq!(click_at(&mut a, (x, y.min(bar - 1))), None);
                let all = rows(&mut a, size);
                assert!(all[(bar - 1) / 2].contains(tab), "{tab} at {size:?}");
                let (x, _) = place_of(&all, tab);
                let light = all[bar - 1].chars().nth(x);
                assert!(bar == 1 || light == Some('▀'), "{tab} at {size:?}");
            }
        }
    }
    // The keys that it names can be pressed there too.
    for (key, opens) in [("shift+tab", "Settings"), ("tab next", "Chat")] {
        let all = rows(&mut a, (160, 44));
        click_at(&mut a, place_of(&all, key));
        let all = rows(&mut a, (160, 44));
        let (x, _) = place_of(&all, opens);
        assert_eq!(all[2].chars().nth(x), Some('▀'), "{key}");
    }
    // A sign for what goes on, and none where nothing does.
    let bar = |name| rows(&mut scene(name), (160, 44))[1].clone();
    assert!(bar("work-many").contains("Workers  2 ") && bar("work-many").contains("Accounts  ! "));
    assert!(!bar("given").contains("Workers  0") && !bar("given").contains('!'));
    // Nor for an account that only stops before its vendor bills, or that gives no number.
    let mut view = at_rest().view();
    let unknown = example::paid(account("codex-1", None));
    view.accounts = vec![stopped_early("claude-1"), unknown];
    let quiet = rows(&mut app(view), (160, 44))[1].clone();
    assert!(!quiet.contains('!'), "{quiet}");
    // A session ended at the limit before the number of the account says so.
    assert!(bar("used-up").contains("Accounts  ! "));
    // Nothing is written over the light, and there is air between it and the accounts.
    let mut a = scene("work-many");
    press(&mut a, &[KeyCode::Tab; 2]);
    let quiet = rows(&mut a, (160, 44));
    assert!(quiet[3].trim().is_empty(), "{quiet:#?}");
    a.show_looking(true);
    for h in [12, 19, 20, 25, 30, 31, 38, 44, 45, 60] {
        let bar = if h > 30 { 3 } else { 1 + usize::from(h > 19) };
        let all = rows(&mut a, (160, h));
        for row in &all[..bar] {
            assert!(!row.contains("Looking"), "{h}: {all:#?}");
        }
    }
    assert!(rows(&mut a, (160, 44))[3].contains("Looking for accounts"));
    // While a question is open these keys do nothing, and nothing names them.
    assert!(quiet[1].contains("tab next"));
    press(&mut a, &[KeyCode::Char('x')]);
    let asks = rows(&mut a, (160, 44));
    assert!(asks.join(" ").contains("Keep it") && !asks[1].contains("tab next"));
}

/// The owner: "a bigger placeholder in a dashed square maybe that would be at the top of the
/// sidebar".
#[test]
fn the_dashboard_has_a_square_above_the_sidebar() {
    let (large, asks) = ((160, 44), "A web page to follow this goal.");
    let square = |name: &str, size| {
        let all = rows(&mut scene(name), size);
        let side = |r: &String| r.chars().skip(usize::from(size.0) - 39).collect::<String>();
        all.iter().map(side).collect::<Vec<_>>()
    };
    let (free, up) = (square("work-many", large), square("page", large));
    assert!(
        free[0].starts_with("╭╴╶─╴") && free[3].starts_with("╰╴╶─╴"),
        "{free:#?}"
    );
    assert!(
        up[0].starts_with("▗▄▄▄") && up[3].starts_with("▝▀▀▀"),
        "{up:#?}"
    );
    // It has its name, a line and a button, no picture, and nothing moves when it is there.
    for (all, name, does, words) in [
        (&free, "+ Dashboard", "Ask for it", asks),
        (&up, "Dashboard", "Open", "http://localhost:4711"),
        (
            &square("page-trouble", large),
            "Dashboard is down",
            "See why",
            "It cannot be opened now.",
        ),
    ] {
        assert!(all[1].contains(name) && all[1].contains(does), "{all:#?}");
        assert!(all[2].contains(words), "{all:#?}");
        assert!(all[..4].iter().all(|r| !r.contains('●')), "{all:#?}");
        assert!(all[5].contains("Keeper"), "{all:#?}");
    }

    // The whole of it takes the press.
    for y in 0..4 {
        for x in [121, 140, 157] {
            let press = |name| {
                let mut a = scene(name);
                rows(&mut a, large);
                let done = click_at(&mut a, (x, y));
                (done, words(&mut a))
            };
            assert!(press("work-many").1.contains("Build me a dashboard"));
            assert_eq!(press("page").0, Some(Do::OpenPage(4711)));
            let (done, said) = press("page-trouble");
            assert!(
                done.is_none() && said.contains("Another program uses"),
                "{said}"
            );
        }
    }

    // In less room it gets smaller, and nothing of the workers and of the accounts is cut for it.
    for (h, is_whole, says) in [
        (44, true, asks),
        (36, true, asks),
        (32, true, "Ask for it"),
        (30, true, "Ask for it"),
        // Here the accounts have one line each in any case, and that leaves room.
        (26, false, asks),
    ] {
        let all = square("work-many", (110, h));
        let text = all.join("\n");
        assert!(text.contains(says), "{h}: {text}");
        let left = text.matches(" % left").count();
        assert_eq!(left == 8, is_whole, "{h}: {text}");
        assert!(
            text.contains("Look at the old") && text.contains("Last result"),
            "{h}: {text}"
        );
        let high = all
            .iter()
            .position(|r| r.starts_with('╰'))
            .map_or(1, |y| y + 1);
        let expected = match h {
            44 | 36 | 26 => 4,
            32 => 3,
            _ => 1,
        };
        assert_eq!(high, expected, "{h}: {text}");
    }
    // On one line in its edge it still has air under it.
    let low = square("work-many", (110, 32));
    assert_eq!(low[3].trim_end(), "│", "{low:#?}");
    assert!(low[4].contains("Keeper  Claude 1"), "{low:#?}");
    // Where not all of the workers fit, it takes no more than its line from them.
    let mut a = scene("work-many");
    let mut v = {
        let mut h = at_rest();
        for n in 1..=14 {
            h.task(&format!("t{n}"), "open", &format!("Part {n}"));
        }
        h.view()
    };
    v.accounts = example::eight();
    v.accounts.truncate(5);
    a.show(v);
    let all = rows(&mut a, (110, 34));
    let text = all.join("\n");
    assert!(text.contains("more") && !text.contains("Part 14"), "{text}");
    assert!(
        all[0].contains("+ Dashboard") && !all[0].contains('╮'),
        "{text}"
    );
    // The port that a service gets has five digits.
    let mut a = scene("page");
    let mut h = at_rest();
    h.page("o1");
    let mut v = h.view();
    v.port = Some(58231);
    v.accounts = example::eight();
    a.show(v);
    let all = rows(&mut a, (110, 34)).join("\n");
    assert!(all.contains("Dashboard localhost:58231 Open "), "{all}");
}

/// The part in front, the dashboard and the signs can be told apart without colours.
#[test]
fn the_top_can_be_read_without_colours() {
    for depth in [Depth::None, Depth::Basic] {
        for (name, says) in [
            ("work-many", "+ Dashboard"),
            ("page", "Dashboard"),
            ("page-trouble", "Dashboard is down"),
        ] {
            let mut a = scene(name);
            a.depth = depth;
            for size in [(160, 44), (110, 32), (80, 24), (60, 20), (40, 12)] {
                for tab in ["Chat", "Workers", "Accounts", "Settings"] {
                    let mut term = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
                    term.draw(|f| a.draw(f)).unwrap();
                    let buf = term.backend().buffer();
                    let bar = if size.1 > 30 {
                        3
                    } else {
                        1 + u16::from(size.1 > 19)
                    };
                    let row = |y| (0..size.0).map(move |x| &buf[(x, y)]);
                    let lit = row(bar - 1).filter(|c| match bar {
                        1 => c.modifier.contains(Modifier::REVERSED),
                        _ => c.symbol() == "▀",
                    });
                    let at_least = tab.len();
                    let lit = lit.count();
                    assert!(
                        (at_least..at_least + 9).contains(&lit),
                        "{tab} at {size:?}: {lit}"
                    );
                    let words: String = row((bar - 1) / 2).map(|c| c.symbol()).collect();
                    assert!(words.contains(tab), "{words}");
                    assert!(
                        size.0 < 80 || tab == "Chat" || words.contains("Dashboard"),
                        "{words}"
                    );
                    press(&mut a, &[KeyCode::Tab]);
                }
            }
            let all = rows(&mut a, (160, 44));
            assert!(all[1].contains(says), "{all:#?}");
            // Dashes are a free place, and a whole edge is a thing that is there.
            let edge = if name == "work-many" {
                "╭╴╶─╴"
            } else {
                "╭─────"
            };
            assert!(all[0].contains(edge), "{all:#?}");
        }
    }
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
    assert!(
        words(&mut a).contains("Claude 1 5h 39 % left"),
        "without a sidebar"
    );
    click(&mut a, "Workers");
    assert!(words(&mut a).contains("Stopped before it began. Not needed."));
    click(&mut a, "Settings");
    assert!(words(&mut a).contains(trouble));
    let narrow = rows(&mut a, (72, 24));
    assert!(narrow[0].contains("Dashboard"), "{}", narrow[0]);
}

/// In the narrowest windows it stands nowhere else.
#[test]
fn the_settings_say_why_the_dashboard_is_down_in_every_window() {
    let mut h = at_rest();
    h.page("o1");
    h.message("n1", "keeper", "Take it.", Some("t1.1"));
    let mut v = h.view();
    let trouble = "Another program uses the address of the page, http://localhost:4711.";
    v.page_trouble = Some(trouble.to_string());
    for size in [(40, 12), (45, 12), (60, 13), (60, 14), (80, 12), (60, 20)] {
        let mut a = app(v.clone());
        press(&mut a, &[KeyCode::BackTab]);
        assert!(page(&mut a, size).contains(trouble), "{size:?}");
        // The chosen row stays in sight, also above a long message, and a press takes the one it is on.
        press(&mut a, &[KeyCode::Down; 8]);
        a.say(
            "No browser opens here. It is at http://localhost:4711.".to_string(),
            false,
        );
        let all = rows(&mut a, size);
        let last = place_of(&all, "Leave, work goes on");
        assert_eq!(click_at(&mut a, last), Some(Do::Leave), "{size:?}");
    }
}

/// Nobody answers in the place of the keeper that was picked: the prompt is blocked, says why, and leads to
/// the page where another one is picked. What was typed stays.
#[test]
fn without_the_keeper_that_was_picked_nothing_is_sent() {
    let now = Utc::now();
    let mut v = at_rest().view();
    v.accounts = vec![account("claude-1", None), account("agy-1", None)];
    v.keeper = Some("agy/big-6".to_string());
    let is_free = |v: &View| !sentence(v, now).contains("not available");
    assert!(is_free(&v));

    let out = |why: &str, then: &str| {
        format!("big-6 is not available as the keeper. {why} Enter picks another keeper. Or {then}")
    };
    let back = "bring it back under Accounts.";
    let mut signed_out = v.clone();
    signed_out.accounts[1].signed_in = false;
    let mut is_off = v.clone();
    is_off.others = vec![example::off(is_off.accounts.remove(1))];
    let mut gone = v.clone();
    gone.accounts.pop();
    for (v, why) in [
        (&signed_out, "Antigravity 1 is signed out."),
        (&is_off, "Antigravity is off."),
        (&gone, "Antigravity is not connected."),
    ] {
        assert_eq!(sentence(v, now), out(why, back));
    }
    // What passes by itself says when.
    let until = now + TimeDelta::minutes(30);
    let mut waits = v.clone();
    for (why, says) in [
        ("limit reached", "Antigravity is used up until "),
        ("the last session failed", "I try again at "),
        (
            BILLED,
            "Antigravity 1 was billed beyond the plan, so I stopped it",
        ),
    ] {
        let why = why.to_string();
        let closed = Closed { until, why };
        waits.accounts[1]
            .limits
            .closed
            .insert("big-6".to_string(), closed);
        let said = sentence(&waits, now);
        assert!(said.contains(says), "{said}");
        assert!(said.ends_with("Or wait, and I go on then."), "{said}");
    }
    // Any account may be the keeper: then one that is out does not matter.
    waits.keeper = None;
    assert!(is_free(&waits));

    let mut a = app(signed_out.clone());
    a.composer.insert("Hello.");
    assert!(words(&mut a).contains("enter pick a keeper"));
    assert_eq!(enter(&mut a), Some(Do::AskModels));
    assert!(words(&mut a).contains("Who is the keeper?"));
    press(&mut a, &[KeyCode::Left]);
    let picked = enter(&mut a);
    assert!(matches!(&picked, Some(Do::Keeper(who)) if who.as_deref() != Some("agy/big-6")));
    // It leads back to the chat, and now it is sent.
    assert_eq!(a.composer.text(), "Hello.");
    signed_out.keeper = Some("claude".to_string());
    a.show(signed_out.clone());
    assert_eq!(enter(&mut a), Some(Do::Say("Hello.".to_string())));

    // One that is at work hears the owner, whoever comes next.
    signed_out.keeper = Some("agy/big-6".to_string());
    let keeper = signed_out
        .sessions
        .iter_mut()
        .rfind(|s| s.role == hx_core::keeper::Role::Keeper);
    let keeper = keeper.unwrap();
    (keeper.state, keeper.end, keeper.ended_at) = (SessionState::Started, None, None);
    signed_out.running = true;
    assert!(is_free(&signed_out));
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

// --- the talk before the start --------------------------------------------------------------------

/// The keeper has asked, the goal is written down, and it is the owner's turn.
fn their_turn(goal: Option<&str>) -> (Home, View) {
    let mut h = Home::draft("An export");
    h.session("w1", None, "claude-1");
    h.message("n2", "keeper", "Which columns?", None);
    let mut v = h.view();
    (v.draft, v.is_owners_turn) = (goal.map(str::to_string), true);
    (h, v)
}

fn begin(goal: &str, text: Option<&str>) -> Option<Do> {
    Some(Do::Begin {
        goal: goal.to_string(),
        text: text.map(str::to_string),
    })
}

/// The owner is in the chat at once, with the field where it stays.
#[test]
fn it_opens_in_the_chat_and_nothing_jumps_with_the_first_words() {
    for size in [(140, 42), (120, 30), (104, 24), (80, 24), (60, 20)] {
        let typed = |view: View| {
            let mut a = app(view);
            a.paste("Hello");
            let all = rows(&mut a, size);
            let (x, y) = place_of(&all, "Hello");
            let edge = all[y].chars().position(|c| c == '│');
            (x, y, edge, all[0].clone())
        };
        let mut talks = Home::draft("An export");
        talks.session("w1", None, "claude-1");
        let start = typed(no_goal(&["claude-1"]));
        assert_eq!(start, typed(talks.view()), "{size:?}");
        assert!(start.0 == 5 && start.1 >= usize::from(size.1) - 5);
    }
    // What could be done on the page before can be done here.
    let mut a = app(no_goal(&["claude-1"]));
    assert!(words(&mut a).starts_with("Chat Workers Accounts Settings"));
    assert_eq!(enter(&mut a), None);
    assert_eq!(esc(&mut a), None);
    assert_eq!(esc(&mut a), None);
    assert!(
        words(&mut a).contains(FIRST_WORDS),
        "there is nothing to go back to"
    );
    assert_eq!(choose(&mut a, "Keeper"), Some(Do::AskModels));
    assert_eq!(choose(&mut a, "Leave"), Some(Do::Leave));
    click(&mut a, "Accounts");
    assert!(words(&mut a).contains("Claude 1"));
    a.paste("Hi");
    assert_eq!(a.composer.text(), "", "letters are keys there");

    // The keeper that was picked cannot serve: the words stay, and the page to pick one opens.
    let mut v = no_goal(&["claude-1"]);
    v.keeper = Some("codex".to_string());
    let mut a = app(v);
    a.paste("An export");
    assert_eq!(enter(&mut a), Some(Do::AskModels));
    assert_eq!(a.composer.text(), "An export");
}

#[test]
fn only_the_whole_word_begins_the_work() {
    let at_start = |typed: &str| {
        let mut a = app(no_goal(&["claude-1"]));
        a.paste(typed);
        (enter(&mut a), a.composer.text().to_string())
    };
    let gone = String::new();
    let one_go = Some(Do::Start("with the tests".to_string()));
    assert_eq!(at_start(" /start with the tests "), (one_go, gone.clone()));
    let lines = Some(Do::Start("one\ntwo".to_string()));
    assert_eq!(at_start("/start\none\ntwo"), (lines, gone.clone()));
    for text in [
        "/started",
        "/start/it.sh fails",
        "/tmp is full",
        "Then /start",
        "/Start",
    ] {
        let talk = Some(Do::Talk(text.to_string()));
        assert_eq!(at_start(text), (talk, gone.clone()));
    }
    // Alone it has nothing to begin, and a part of it is written out.
    assert_eq!(at_start("/start"), (None, "/start".to_string()));
    assert_eq!(at_start("/"), (None, "/start ".to_string()));

    let in_talk = |goal, typed: &str| {
        let mut a = app(their_turn(goal).1);
        a.paste(typed);
        (enter(&mut a), a.composer.text().to_string())
    };
    let goal = "# An export\nas CSV";
    assert_eq!(
        in_talk(Some(goal), "  /start\n"),
        (begin(goal, None), gone.clone())
    );
    let with = begin(goal, Some("All of them."));
    assert_eq!(
        in_talk(Some(goal), "/start All of them."),
        (with, gone.clone())
    );
    assert_eq!(
        in_talk(None, "/start"),
        (begin("An export", None), gone.clone())
    );
    assert_eq!(in_talk(Some(goal), "/sta"), (None, "/start".to_string()));
    let say = Some(Do::Say("go".to_string()));
    assert_eq!(in_talk(Some(goal), "go"), (say, gone.clone()));

    // Once the work goes on it is no command, and nobody means to say it.
    let mut a = app(at_rest().view());
    a.paste("/start");
    assert_eq!(enter(&mut a), None);
    assert!(words(&mut a).contains("The work has already begun."));
    a.paste("/s");
    assert!(!words(&mut a).contains("/start"));
    assert_eq!(enter(&mut a), Some(Do::Say("/s".to_string())));
}

/// What the window shows is what is started, however it is asked for, and no try is lost.
#[test]
fn the_goal_in_sight_is_the_one_that_starts() {
    let (_h, v) = their_turn(Some("# One"));
    let mut a = app(v.clone());
    a.paste("wait, ");
    let foot = words(&mut a);
    assert!(!foot.contains("/start begin"), "{foot}");
    let mut a = app(v.clone());
    assert_eq!(click(&mut a, "/start begin the work"), begin("# One", None));

    // It did not arrive: it is in the field again.
    a.paste("/start and more");
    let act = enter(&mut a).unwrap();
    a.begin(&act);
    assert!(words(&mut a).contains("Copying the project"));
    a.end(Some("The disk is full.".to_string()));
    assert_eq!(a.composer.text(), "/start and more");
    // While the owner puts something in other words, the goal in sight is that of the talk they leave.
    let mut a = app(v.clone());
    press(
        &mut a,
        &[KeyCode::Esc, KeyCode::Esc, KeyCode::Up, KeyCode::Enter],
    );
    press(&mut a, &[KeyCode::Enter]);
    assert_eq!(a.composer.text(), "An export");
    for typed in ["/start An import", "/start"] {
        a.composer = Default::default();
        a.paste(typed);
        let said = words(&mut a);
        assert!(!said.contains("begins the work"), "{said}");
        assert_eq!(enter(&mut a), None);
        assert!(words(&mut a).contains("First send this without /start"));
        assert_eq!(a.composer.text(), typed);
    }

    // Without a keeper it is not sent, and stays, also when another one still waits.
    let mut out = v;
    out.keeper = Some("codex-7".to_string());
    let mut a = app(out);
    a.paste("/start");
    assert_eq!(enter(&mut a), Some(Do::AskModels));
    assert_eq!(a.composer.text(), "/start");
}

#[test]
fn the_owner_sees_whose_turn_it_is() {
    let now = Utc::now();
    let (mut h, v) = their_turn(None);
    assert_eq!(sentence(&v, now), "It is your turn.");
    let mut a = app(v.clone());
    let said = words(&mut a);
    assert!(
        !said.contains("thinking") && !said.contains("esc stop"),
        "{said}"
    );
    assert!(!said.contains("At work"), "{said}");
    assert_eq!(esc(&mut a), None, "nothing is to be stopped");
    // Others may use up its account meanwhile: this one can still be spoken to.
    let mut closed_now = v;
    closed_now.accounts = vec![closed(account("claude-1", None), now + TimeDelta::hours(1))];
    assert_eq!(sentence(&closed_now, now), "It is your turn.");

    h.message("n3", "owner", "All of them.", None);
    let mut v = h.view();
    assert_eq!(sentence(&v, now), "The keeper is thinking.");
    assert_eq!(esc(&mut app(v.clone())), Some(Do::Interrupt));
    // It has ended after a while without a word, and had read all that was said.
    v.sessions[0].state = SessionState::Ended;
    v.sessions[0].end = Some(SessionEnd::Ended);
    v.sessions[0].ended_at = Some(Utc::now());
    assert_eq!(sentence(&v, now), "I go on in a moment.");
    v.sessions[0].seen = vec!["n3".to_string()];
    assert_eq!(sentence(&v, now), "It is your turn.");
    // Nor does one come when hx broke off while it waited.
    v.sessions[0].end = Some(SessionEnd::Lost);
    assert_eq!(sentence(&v, now), "It is your turn.");
}

/// A model may begin the goal with anything that Markdown has.
#[test]
fn a_goal_is_named_by_its_first_words() {
    let goals = [
        ("---\ntitle: A card\n---\n# Real", "title: A card"),
        ("***\n\n# A card", "A card"),
        ("```\nA card\n```", "A card"),
        ("#\n- - -\n\n> **A** card", "A card"),
        ("---", ""),
    ];
    for (goal, name) in goals {
        let (mut h, v) = their_turn(Some(goal));
        let said = page(&mut app(v.clone()), (80, 24));
        let line = format!("Goal {name} ctrl+g opens it").replace("  ", " ");
        assert!(said.contains(&line), "{said}");
        h.starts(Some(goal));
        for v in [v, h.view()] {
            let mut a = app(v);
            click(&mut a, "Settings");
            let said = page(&mut a, (120, 30));
            assert!(said.contains(format!("Goal {name}").trim()), "{said}");
        }
    }
}

/// The owner types right after `hx`, before the goal is read.
#[test]
fn no_letter_is_lost_at_the_start() {
    let mut a = App::new(Utc::now());
    press(&mut a, &[KeyCode::Char('m'), KeyCode::Char('a')]);
    a.paste("ke it");
    press(&mut a, &[KeyCode::Enter]);
    a.show(their_turn(None).1);
    assert_eq!(a.composer.text(), "make it");
    assert_eq!(enter(&mut a), Some(Do::Say("make it".to_string())));
}

/// The lines that are new since the owner last wrote have a mark, and what is new comes into sight.
#[test]
fn the_goal_is_seen_to_change() {
    let size = (120, 30);
    let marked = |a: &mut App| {
        let all = rows(a, size);
        let its = all.iter().filter_map(|r| r.split_once("▎ "));
        its.map(|(_, r)| r.trim_end_matches([' ', '│', '┃']).to_string())
            .collect::<Vec<_>>()
    };
    let (mut h, mut v) = their_turn(None);
    let mut a = app(v.clone());
    let quiet = rows(&mut a, size).join(" ");
    assert!(quiet.contains("It takes shape here while we talk."));
    v.draft = Some("# An export\n\nOne file.\n\n- all columns".to_string());
    a.show(v.clone());
    let all = rows(&mut a, size).join(" ");
    assert!(
        all.contains("One file.") && marked(&mut a).is_empty(),
        "all of it is new"
    );
    h.message("n3", "owner", "Make it two.", None);
    v.messages = h.view().messages;
    a.show(v.clone());
    v.draft = Some("# An export\n\nTwo files.\n\n- all columns".to_string());
    a.show(v.clone());
    assert_eq!(marked(&mut a), ["Two files."]);
    let many: String = (0..60).map(|n| format!("- point {n}\n")).collect();
    v.draft = Some(format!("{}\n{many}- the last one", v.draft.unwrap()));
    a.show(v.clone());
    h.message("n4", "owner", "Not the last one.", None);
    v.messages = h.view().messages;
    a.show(v.clone());
    assert!(marked(&mut a).is_empty());
    v.draft = v.draft.map(|text| text.replace("the last one", "one more"));
    a.show(v);
    assert_eq!(marked(&mut a), ["- one more"]);

    // The wheel scrolls what it is over.
    let mut wheel = |column: u16| {
        let kind = MouseEventKind::ScrollUp;
        let (row, modifiers) = (10, KeyModifiers::NONE);
        for _ in 0..40 {
            a.mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers,
            });
        }
        rows(&mut a, size).join(" ").contains("Two files.")
    };
    assert!(!wheel(20));
    assert!(wheel(100));
}

#[test]
fn the_whole_goal_is_a_page_that_leads_back() {
    let opens = |a: &mut App| {
        assert_eq!(
            a.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
            None
        );
    };
    let text = "# An export\n\nOne file.";
    let (mut h, v) = their_turn(Some(text));
    let mut a = app(v);
    for how in 0..2 {
        match how {
            0 => opens(&mut a),
            _ => assert_eq!(
                click(&mut a, "Goal An export".split(' ').next().unwrap()),
                None
            ),
        }
        let said = words(&mut a);
        assert!(said.contains("Goal An export One file. esc back"), "{said}");
        esc(&mut a);
        assert!(words(&mut a).contains("Which columns?"));
    }
    // Typing there talks, as everywhere.
    opens(&mut a);
    press(&mut a, &[KeyCode::Char('/')]);
    assert!(words(&mut a).contains("begins the work with the goal as it stands"));

    // After the start it is under Settings, and Esc leads back there.
    h.starts(Some(text));
    let mut a = app(h.view());
    assert_eq!(choose(&mut a, "Goal"), None);
    let said = words(&mut a);
    let page = "Goal An export One file. /goal change it esc back";
    assert!(said.contains(page), "{said}");
    esc(&mut a);
    assert!(words(&mut a).contains("enter do it"));

    // The key puts the word before what is typed, and does no more.
    for (typed, then) in [
        ("", "/goal "),
        ("Two files.", "/goal Two files."),
        ("/go", "/goal "),
        ("/goal Two", "/goal Two"),
    ] {
        let mut a = app(h.view());
        a.paste(typed);
        opens(&mut a);
        assert_eq!(click(&mut a, "/goal change it"), None);
        assert_eq!(a.composer.text(), then);
        assert!(words(&mut a).contains("/goal stops the workers"));
    }
}

/// The talk stays, and the owner goes back to nothing that was said in it.
#[test]
fn after_the_start_the_way_back_ends_there() {
    let (mut h, v) = their_turn(Some("# An export"));
    let mut a = app(v);
    press(&mut a, &[KeyCode::Esc, KeyCode::Esc]);
    let said = words(&mut a);
    assert!(said.contains("Rewind to An export"), "{said}");
    assert!(!said.contains("The goal"), "{said}");

    h.starts(Some("# An export\nof everything"));
    h.message("n3", "owner", "Is it done?", None);
    let mut a = app(h.view());
    let said = words(&mut a);
    let talk = "› An export ● Which columns? › /start ⎿ The work began. The goal is under \
        Settings. › Is it done?";
    assert!(said.contains(talk), "{said}");
    let narrow = page(&mut app(h.view()), (40, 12));
    assert!(narrow.contains("is under Settings."), "{narrow}");
    press(
        &mut a,
        &[
            KeyCode::Esc,
            KeyCode::Esc,
            KeyCode::Up,
            KeyCode::Up,
            KeyCode::Up,
        ],
    );
    let said = words(&mut a);
    let list = said.split("Rewind to ").nth(1).unwrap();
    assert!(
        list.starts_with("› # An export of everything The goal Is it done?"),
        "{said}"
    );
    press(&mut a, &[KeyCode::Enter, KeyCode::Enter]);
    let said = words(&mut a);
    assert!(
        said.contains("› /start") && !said.contains("› Is it done?"),
        "{said}"
    );
    assert_eq!(a.composer.text(), "# An export\nof everything");
}

/// The file of the keeper is read as the file of an agent, and the wait for the owner is no step.
#[test]
fn the_records_of_a_draft_are_read_as_they_are() {
    let root = tempfile::TempDir::new().unwrap();
    let (homes, project) = (root.path().join("hx"), root.path().join("shop"));
    std::fs::create_dir_all(&homes).unwrap();
    std::fs::create_dir(&project).unwrap();
    let (none, draft) = (Images::new(), Opened::Draft);
    let home = open_goal(&homes, &project, "An export", &none, draft).unwrap();
    let read = || read_goal(&home).unwrap();
    let v = read();
    assert!(v.is_draft && v.draft.is_none() && v.versions.is_empty());
    assert_eq!(v.messages[0].text, "An export");
    let own = homes
        .join("work")
        .join(home.strip_prefix(homes.join("goals")).unwrap());
    let file = own.join("keeper/goal.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, " \n").unwrap();
    assert_eq!(read().draft, None);
    std::fs::write(&file, "x".repeat(70_000)).unwrap();
    let long = read();
    let kept = long.draft.clone().unwrap();
    assert_eq!(kept, "x".repeat(64 * 1024));
    // The window says so, and what it starts does not.
    let mut a = app(long);
    a.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
    words(&mut a);
    press(&mut a, &[KeyCode::End]);
    assert!(words(&mut a).contains("The rest is too long: it is not shown and not started."));
    a.paste("/start");
    assert_eq!(enter(&mut a), begin(&kept, None));
    std::fs::remove_file(&file).unwrap();
    std::fs::write(own.join("secret"), "x").unwrap();
    symlink(own.join("secret"), &file).unwrap();
    assert_eq!(read().draft, None, "no link is followed");

    let mut h = Home::draft("An export");
    h.session("w1", None, "claude-1");
    let command = |id: &str, line: &str| does(id, "Bash", json!({"command": line}));
    let wait = "./ask wait owner";
    h.message("n2", "keeper", "Which columns?", None);
    h.message("n3", "owner", "All.", None);
    h.message("n4", "keeper", "Good.", None);
    h.stream(
        "w1",
        &[
            command("1", "./ask say \"Which columns?\""),
            did("1", "said", false, json!(null)),
            command("2", wait),
            did("2", "Command timed out", true, json!(null)),
            command("3", wait),
            did("3", "The owner wrote: \"All.\"", false, json!(null)),
            command("4", "ls columns"),
            did("4", "all", false, json!(null)),
            command("5", "./ask say Good."),
            did("5", "said", false, json!(null)),
            command("6", wait),
        ],
    );
    let mut v = h.view();
    v.is_owners_turn = true;
    let mut a = app(v);
    let said = words(&mut a);
    let talk = "› An export ● Which columns? › All. ● 1 command ● Good. It is your turn.";
    assert!(said.contains(talk), "{said}");

    // One that only printed its answer is heard all the same.
    let mut h = Home::draft("An export");
    h.session("w1", None, "claude-1");
    let answer = [
        says("a", "I look first.", 10, 0),
        says("b", "Which columns?", 10, 0),
        command("1", wait),
    ];
    h.stream("w1", &answer);
    let mut v = h.view();
    v.is_owners_turn = true;
    let said = words(&mut app(v));
    let talk = "› An export ● Which columns? It is your turn.";
    assert!(said.contains(talk), "{said}");
}

// --- the goal is changed during the work ----------------------------------------------------------

/// Work that began without a talk, with a page, and then `/goal`.
fn opened_again() -> Home {
    let mut h = Home::new("An export");
    h.page("o1");
    h.session("w1", None, "claude-1");
    h.message("n1", "owner", "As CSV.", None);
    h.message("n2", "keeper", "It is under way.", None);
    h.status("41 of 44 checks pass.");
    h.task("t1", "open", "Begin.");
    h.opens("An export", &["t1"]);
    let planned = json!({"end": "stopped", "wake_at": Utc::now() + TimeDelta::hours(3)});
    h.session_ended("w1", "keeper", "claude-1", planned);
    h
}

/// The same with this in the file of the goal, as `/goal` leaves it there.
fn seen_again(h: &Home, goal: &str) -> View {
    let mut v = h.view();
    v.draft = Some(goal.to_string());
    v
}

#[test]
fn during_the_work_the_other_word_counts() {
    let type_in = |view: View, typed: &str| {
        let mut a = app(view);
        a.paste(typed);
        let act = enter(&mut a);
        (act, a.composer.text().to_string(), words(&mut a))
    };
    let goal = |text: Option<&str>| Some(Do::Goal(text.map(str::to_string)));
    let mut stopped = at_rest().view();
    stopped.stopped = true;
    for view in [at_rest().view(), stopped] {
        for (typed, act) in [
            (" /goal\n", goal(None)),
            ("/goal The invoices too.", goal(Some("The invoices too."))),
            ("/goal\none\ntwo", goal(Some("one\ntwo"))),
        ] {
            let (does, left, _) = type_in(view.clone(), typed);
            assert_eq!((does, left.as_str()), (act, ""));
        }
        // It is written out first, with room for words behind it.
        for part in ["/", "/go"] {
            let (act, left, said) = type_in(view.clone(), part);
            assert_eq!((act, left.as_str()), (None, "/goal "));
            assert!(
                said.contains("Measurements and instruments stay."),
                "{said}"
            );
        }
    }
    for text in ["/goals", "/goal/it.sh fails", "The /goal", "/Goal", "/tmp"] {
        let (act, ..) = type_in(at_rest().view(), text);
        assert_eq!(act, Some(Do::Say(text.to_string())));
    }

    // The word that has nothing to do sends nothing, and what stands behind it stays.
    let (_h, draft) = their_turn(Some("# One"));
    let talks = "We are already working out the goal.";
    let begins = "Enter sends what you write: we work out the goal together.";
    for (view, word, why) in [
        (at_rest().view(), "/start", "The work has already begun."),
        (draft.clone(), "/goal", talks),
        (seen_again(&opened_again(), "An export"), "/goal", talks),
        (no_goal(&["claude-1"]), "/goal", begins),
    ] {
        for words in ["", "Two files."] {
            let (act, left, said) = type_in(view.clone(), &format!("{word} {words}"));
            assert_eq!((act, left.as_str()), (None, words));
            assert!(said.contains(why), "{said}");
        }
    }
}

/// Such as when an older engine does not know it, or nobody can be spoken to.
#[test]
fn a_goal_that_was_not_opened_again_leaves_the_words_in_the_field() {
    let mut a = app(at_rest().view());
    a.paste("/goal The invoices too.");
    let act = enter(&mut a).unwrap();
    a.begin(&act);
    assert!(words(&mut a).contains("Stopping"));
    a.paste("And soon.");
    a.end(Some(
        "This goal still runs with hx from before.".to_string(),
    ));
    assert!(words(&mut a).contains("This goal still runs with hx from before."));
    assert_eq!(a.composer.text(), "/goal The invoices too.\nAnd soon.");

    let mut view = at_rest().view();
    view.keeper = Some("codex-7".to_string());
    let mut a = app(view);
    a.paste("/goal Smaller.");
    assert_eq!(enter(&mut a), Some(Do::AskModels));
    assert_eq!(a.composer.text(), "/goal Smaller.");

    // While something is put in other words it is not clear what goes back.
    let mut a = app(at_rest().view());
    let back = [KeyCode::Esc, KeyCode::Esc, KeyCode::Up, KeyCode::Enter];
    press(&mut a, &back);
    press(&mut a, &[KeyCode::Enter]);
    a.composer = Default::default();
    a.paste("/goal An import");
    assert_eq!(enter(&mut a), None);
    let said = words(&mut a);
    assert!(
        said.contains("First send this without /goal, or cancel it."),
        "{said}"
    );
    assert_eq!(a.composer.text(), "/goal An import");
}

/// Nobody is asked, nothing turns, and what was planned or stood there for the work says nothing now.
#[test]
fn after_the_word_alone_it_is_the_owners_turn() {
    let h = opened_again();
    let v = seen_again(&h, "An export");
    let now = Utc::now();
    assert_eq!(
        sentence(&v, now),
        "It is your turn. Tell me what should change."
    );
    let mut a = app(v.clone());
    let said = words(&mut a);
    let talk =
        "› An export ● 1 instrument set › As CSV. ● It is under way. ● Worked for 0s, 1 task \
        stopped › /goal ⎿ The work stopped. Measurements and instruments stay. It is your turn.";
    assert!(said.contains(talk), "{said}");
    assert!(
        !said.contains("41 of 44") && !said.contains("rewind"),
        "{said}"
    );
    // There is nothing to go back to in this talk yet.
    assert_eq!(esc(&mut a), None);
    assert_eq!(esc(&mut a), None);
    assert!(!words(&mut a).contains("ewind"));
    // The agents are still ending, or no engine runs.
    let mut ending = v.clone();
    ending.sessions[0].state = SessionState::Started;
    let mut alone = v;
    alone.running = false;
    for v in [ending, alone] {
        assert!(sentence(&v, now).starts_with("It is your turn."));
    }

    // The words wake the keeper at once, and not when the one before had planned to come.
    let mut h = h;
    h.message("n3", "owner", "As XML.", None);
    let v = h.view();
    assert_eq!(sentence(&v, now), "I go on in a moment.");
    // A call from before still runs, and that is no reason to wait.
    h.call("c1", None, None, "");
    h.session("w2", None, "claude-1");
    h.session_ended("w2", "keeper", "claude-1", json!({"seen": ["n3"]}));
    let says = "It is your turn. An instrument is still at work.";
    assert_eq!(sentence(&h.view(), now), says);
    h.starts(Some("An export"));
    assert_eq!(sentence(&h.view(), now), "An instrument is at work.");
    h.call("c1", None, Some("ended"), "");
    assert_eq!(
        sentence(&h.view(), now),
        "I go on in a moment.",
        "it was started"
    );
}

/// The page is online, and stands where it did. The goal is held against the one that was in force.
#[test]
fn the_goal_in_force_stands_beside_the_talk_and_its_changes_are_marked() {
    let size = (120, 30);
    let mut h = opened_again();
    let marked = |a: &mut App| {
        let all = rows(a, size);
        let its = all.iter().filter_map(|r| r.split_once("▎ "));
        its.map(|(_, r)| r.trim().to_string()).collect::<Vec<_>>()
    };
    let mut before = at_rest().view();
    before.goal = Some("An export".to_string());
    before.home = Some(h.dir.path().to_path_buf());
    let mut a = app(before);
    a.show(seen_again(&h, "An export"));
    let all = rows(&mut a, size);
    let (x, page) = place_of(&all, "http://localhost:4711");
    let goal = all.iter().position(|r| r.trim_end().ends_with(" Goal"));
    assert!(Some(page) < goal && marked(&mut a).is_empty(), "{all:#?}");
    assert_eq!(click_at(&mut a, (x, page)), Some(Do::OpenPage(4711)));

    a.show(seen_again(&h, "An export\n\nAs XML."));
    assert_eq!(marked(&mut a), ["As XML."]);
    // Also in a window that was opened only now. Later it is what is new since their last words.
    let mut new = app(seen_again(&h, "An export\n\nAs XML."));
    assert_eq!(marked(&mut new), ["As XML."]);
    let narrow = words(&mut new);
    assert!(narrow.contains("Goal, changed An export"), "{narrow}");
    h.message("n3", "owner", "And CSV.", None);
    a.show(seen_again(&h, "An export\n\nAs XML."));
    a.show(seen_again(&h, "An export\n\nAs XML.\n\nAnd as CSV."));
    assert_eq!(marked(&mut a), ["And as CSV."]);
    assert!(!words(&mut a).contains("It takes shape"));
}

/// What is said and done stands in its order through several rounds, and the way back ends at the last
/// one.
#[test]
fn several_rounds_stand_in_the_talk() {
    let mut h = Home::draft("An export");
    let answers = |h: &mut Home, id: &str, text: &str| {
        h.session(id, None, "claude-1");
        let wait = does("1", "Bash", json!({"command": "./ask wait owner"}));
        h.stream(id, &[says("a", text, 10, 0), wait]);
    };
    answers(&mut h, "w1", "Which columns?");
    h.session_ended(
        "w1",
        "keeper",
        "claude-1",
        json!({"end": "stopped", "seen": ["n1"]}),
    );
    h.starts(Some("# An export"));
    h.session("w2", None, "claude-1");
    h.message("n2", "owner", "Is it done?", None);
    h.message("n3", "keeper", "Nearly.", None);
    h.stream("w2", &[says("a", "I note this for myself.", 10, 0)]);
    h.opens("# An export", &[]);
    h.session_ended("w2", "keeper", "claude-1", json!({"end": "stopped"}));
    h.message("n4", "owner", "As XML.", None);
    answers(&mut h, "w3", "All of it?");

    let mut v = seen_again(&h, "# An export");
    v.is_owners_turn = true;
    let mut a = app(v);
    let page_of = |a: &mut App| page(a, (100, 60));
    let said = page_of(&mut a);
    let first = "› An export Which columns? › /start ⎿ The work began. The goal is under Settings. \
        › Is it done? Nearly. Worked for 0s, 10 tokens › /goal ⎿ The work stopped. Measurements and \
        instruments stay. › As XML. All of it?";
    assert!(said.contains(first), "{said}");
    press(&mut a, &[KeyCode::Esc, KeyCode::Esc]);
    let said = page_of(&mut a);
    let list = said.split("Rewind to ").nth(1).unwrap();
    assert!(list.starts_with("As XML."), "{said}");
    esc(&mut a);
    a.paste("/start");
    let kept = begin("# An export", None);
    assert_eq!(enter(&mut a), kept);

    h.session_ended(
        "w3",
        "keeper",
        "claude-1",
        json!({"end": "stopped", "seen": ["n4"]}),
    );
    h.starts(Some("# An export\nas XML"));
    h.message("n5", "owner", "Hurry.", None);
    let mut a = app(h.view());
    let said = page_of(&mut a);
    let second =
        "› As XML. All of it? › /start ⎿ The work goes on. The goal is under Settings. › Hurry.";
    assert!(said.contains(first) && said.contains(second), "{said}");
    // The goal in other words takes back what came after the last start, and nothing before it.
    let back = [KeyCode::Esc, KeyCode::Esc, KeyCode::Up, KeyCode::Up];
    press(&mut a, &back);
    let said = page_of(&mut a);
    let list = said.split("Rewind to ").nth(1).unwrap();
    assert!(
        list.starts_with("› # An export as XML The goal Hurry."),
        "{said}"
    );
    press(&mut a, &[KeyCode::Enter, KeyCode::Enter]);
    let said = page_of(&mut a);
    assert!(
        said.contains("The work goes on.") && !said.contains("Hurry."),
        "{said}"
    );
    assert_eq!(a.composer.text(), "# An export\nas XML");
}

/// The word alone asks nobody, so the workers stop also while the keeper that was picked is out.
#[test]
fn the_work_stops_without_a_keeper() {
    let mut h = at_rest();
    h.task("t1", "running", "Begin.");
    h.session("w2", Some("t1"), "claude-1");
    let mut view = h.view();
    view.keeper = Some("codex-7".to_string());
    let mut a = app(view);
    a.paste("/go");
    assert_eq!(enter(&mut a), None);
    assert_eq!(a.composer.text(), "/goal ");
    assert!(words(&mut a).contains("enter change the goal"));
    assert_eq!(enter(&mut a), Some(Do::Goal(None)));
}

/// What the owner said stays in the talk where they said it, also the goal in other words.
#[test]
fn the_goal_in_other_words_stays_in_the_talk() {
    let reworded = |h: &mut Home, id: &str, text: &str| {
        let data = json!({"id": id, "who": "owner", "text": text, "instead_of": GOAL});
        h.add("message.said", "owner", data);
    };
    let page_of = |h: &Home| page(&mut app(h.view()), (100, 60));
    let mut h = Home::draft("An export");
    h.starts(Some("# An export"));
    reworded(&mut h, "n2", "An export with dates");
    let before = "› An export › /start ⎿ The work began. The goal is under Settings. \
        › An export with dates";
    assert!(page_of(&h).contains(before));
    h.opens("An export with dates", &[]);
    let opened = "› /goal ⎿ The work stopped. Measurements and instruments stay.";
    let said = page_of(&h);
    assert!(said.contains(&format!("{before} {opened}")), "{said}");
    h.message("n3", "owner", "As XML.", None);
    h.starts(Some("# An XML export"));
    reworded(&mut h, "n4", "An XML export with times");
    let said = page_of(&h);
    let all = format!(
        "{before} {opened} › As XML. › /start ⎿ The work goes on. The goal is under Settings. \
        › An XML export with times"
    );
    assert!(said.contains(&all), "{said}");

    // Without a talk before it the goal stands once, in its last words.
    let mut h = Home::new("An import");
    reworded(&mut h, "n1", "An import with dates");
    h.opens("An import with dates", &[]);
    let said = page_of(&h);
    let all = format!("› An import with dates {opened}");
    assert!(said.contains(&all), "{said}");
    assert_eq!(said.matches("› An import").count(), 1, "{said}");
}

/// It only copies text into the field, so it does not end where going back does.
#[test]
fn what_was_said_before_comes_back_into_the_field_in_each_talk() {
    let mut h = Home::new("An export");
    h.message("n1", "owner", "A long thing.", None);
    let recalls = |h: &Home| {
        let mut a = app(h.view());
        words(&mut a);
        let mut all = Vec::new();
        for _ in 0..4 {
            press(&mut a, &[KeyCode::Up]);
            all.push(a.composer.text().to_string());
        }
        all
    };
    let first = ["A long thing.", "An export", "An export", "An export"];
    assert_eq!(recalls(&h), first);
    h.opens("An export", &[]);
    assert_eq!(recalls(&h), first);
    h.message("n2", "owner", "As XML.", None);
    h.starts(Some("An XML export"));
    let all = ["As XML.", "A long thing.", "An XML export", "An export"];
    assert_eq!(recalls(&h), all);
}

/// Closing the window ends no measurement, and the settings say so.
#[test]
fn a_call_that_runs_during_the_talk_goes_on_without_the_window() {
    let mut h = opened_again();
    h.call("c1", None, None, "");
    let leave = |view: View| {
        let mut a = app(view);
        click(&mut a, "Settings");
        settings(&mut a).pop().unwrap()
    };
    assert_eq!(leave(h.view()), "Leave, work goes on");
    let mut alone = h.view();
    alone.running = false;
    assert_eq!(leave(alone), "Leave");
    h.call("c1", None, Some("ended"), "");
    assert_eq!(leave(h.view()), "Leave");
}

#[test]
fn a_task_that_goal_stopped_before_it_began_says_why() {
    let mut a = app(opened_again().view());
    click(&mut a, "Workers");
    for size in [(80, 24), (60, 20)] {
        let said = page(&mut a, size);
        let why = "Stopped before it began. The owner stopped the work to change the goal";
        assert!(said.contains(why), "{said}");
    }
}

/// Where another goal stood is not where this one stands.
#[test]
fn the_status_of_another_goal_does_not_come_back() {
    let status = "41 of 44 checks pass.";
    let mut h = opened_again();
    h.starts(Some("An export"));
    assert!(words(&mut app(h.view())).contains(status));
    h.opens("An export", &[]);
    h.starts(Some("A game"));
    assert!(!words(&mut app(h.view())).contains(status));
    h.status("The rules are written.");
    assert!(words(&mut app(h.view())).contains("The rules are written."));
}

/// The owner's own words are never cut, however long they are.
#[test]
fn a_long_goal_goes_on_whole() {
    let root = tempfile::TempDir::new().unwrap();
    let (homes, project) = (root.path().join("hx"), root.path().join("shop"));
    std::fs::create_dir_all(&homes).unwrap();
    std::fs::create_dir(&project).unwrap();
    let goal = format!("{}\nAnd never touch the last line.", "x é ".repeat(20_000));
    let home = open_goal(&homes, &project, &goal, &Images::new(), Opened::Started).unwrap();
    let decision = OwnerDecision::Goal { text: None };
    let command = OwnerCommand::Decide { decision };
    let answer = send_owner_command(&home, command, StdDuration::ZERO).unwrap();
    assert!(answer.ok, "{}", answer.message);
    let mut view = read_goal(&home).unwrap();
    assert!(!view.is_draft_cut);
    view.accounts = vec![account("claude-1", None)];
    let mut a = app(view);
    a.paste("/start");
    assert!(words(&mut a).contains("goes on with the goal as it was"));
    assert_eq!(enter(&mut a), begin(&goal, None));
}
