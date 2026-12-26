//! What stands in front of a view: the page of a record, the palette, help, the log, the stop,
//! and the screen before the first ledger.

use std::fs;
use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use hx_bench::supervisor::SupervisorLock;
use hx_core::{sha256_hex, Ledger};
use hx_tui::actions::Act;
use hx_tui::app::{App, Intent, Overlay, Purpose, Tone, View};
use hx_tui::data::Ask;
use hx_tui::demo::DemoWorkspace;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::{json, Value};

const SIZES: [(u16, u16); 6] = [(160, 48), (120, 36), (80, 24), (60, 20), (40, 12), (20, 5)];
/// What the demo hides behind the embargo.
const SECRETS: [&str; 2] = ["EMBARGOED_SECRET", "DO_NOT_LEAK"];

fn demo() -> (DemoWorkspace, App) {
    let ws = DemoWorkspace::create().unwrap();
    let app = App::inline(ws.home.clone(), true);
    (ws, app)
}

fn nowhere() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    let app = App::inline(dir.path().to_path_buf(), false);
    (dir, app)
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn chord(app: &mut App, c: char, with: KeyModifiers) {
    app.handle_key(KeyEvent::new(KeyCode::Char(c), with));
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn find(app: &mut App, text: &str) {
    press(app, KeyCode::Char(':'));
    typed(app, text);
}

fn screen(app: &mut App, (w, h): (u16, u16)) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| hx_tui::ui::render(f, app)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..h)
        .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n")
        .collect()
}

/// All that can be read by scrolling the overlay in front from its first line to its last.
fn read_through(app: &mut App, size: (u16, u16)) -> String {
    let mut all = screen(app, size);
    // Down first walks what is in sight, so a picture that stays the same is not yet the end.
    let mut same = 0;
    while same <= size.1 {
        press(app, KeyCode::Down);
        let next = screen(app, size);
        if all.ends_with(&next) {
            same += 1;
        } else {
            same = 0;
            all += &next;
        }
    }
    all
}

fn events(home: &Path) -> String {
    fs::read_to_string(home.join("ledger").join("events.jsonl")).unwrap()
}

fn append(ledger: &mut Ledger, kind: &str, by: &str, data: Value) {
    ledger.append(kind, by, data).unwrap();
}

fn click(app: &mut App, x: u16, y: u16) {
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    });
}

fn click_on(app: &mut App, test: impl Fn(&Intent) -> bool) {
    let at = app
        .hits()
        .iter()
        .rev()
        .find(|(_, i)| test(i))
        .map(|(r, _)| (r.x, r.y))
        .expect("nothing to click");
    click(app, at.0, at.1);
}

fn page(app: &App) -> String {
    match app.overlays.last() {
        Some(Overlay::Record(s)) => s.id().to_string(),
        other => panic!("no page in front: {other:?}"),
    }
}

fn query(app: &App) -> String {
    match app.overlays.last() {
        Some(Overlay::Palette(s)) => s.query.text().to_string(),
        other => panic!("no palette in front: {other:?}"),
    }
}

type Test = fn(&Act) -> bool;

// ------------------------------------------------------------------ record

/// Legs have their page in their own view.
const IDS: [&str; 18] = [
    "g1", "b1", "p1", "p3", "p4", "r1", "a1", "q1", "q4", "q22", "v1", "v2", "v22", "c1", "c4",
    "c21", "c27", "pr1",
];

#[test]
fn every_record_has_a_page_that_draws_at_every_size() {
    let (_ws, mut app) = demo();
    for id in IDS {
        app.open(id);
        assert_eq!(page(&app), id);
        for motion in [false, true] {
            app.motion = motion;
            for size in SIZES {
                screen(&mut app, size);
            }
        }
        let text = screen(&mut app, (160, 48));
        assert!(text.contains(id), "{id} is not named on its page");
        app.overlays.clear();
    }
}

#[test]
fn a_verdict_says_what_was_measured_why_and_from_what() {
    let (_ws, mut app) = demo();
    app.open("v1");
    let text = screen(&mut app, (120, 36));
    for part in [
        "A real gain on cache tiling",
        "give or take 0.06",
        "times its own error: not chance",
        "+0.61 in this pool",
        "Rests on",
        " b1 ",
        " l1 ",
        " q1 ",
        "Used by",
        " pr1 ",
    ] {
        assert!(text.contains(part), "missing {part}\n{text}");
    }
    app.overlays.clear();
    app.go(View::System);
    app.tick(1.0);
    app.open("v22");
    let text = screen(&mut app, (120, 36));
    assert!(
        text.contains("A real loss") && text.contains("give or take"),
        "{text}"
    );
    assert!(
        !text.contains("real gain") && !text.contains("chance to pass"),
        "{text}"
    );
}

#[test]
fn a_small_screen_scrolls_to_everything_behind_m() {
    let (_ws, mut app) = demo();
    app.open("v1");
    let short = screen(&mut app, (160, 48));
    assert!(!short.contains("Built by") && !short.contains("jobs against"));
    press(&mut app, KeyCode::Char('m'));
    let all = read_through(&mut app, (40, 12));
    for part in [
        "real gain",
        "+0.42, give or take 0.06",
        "At most",
        "4 jobs against b1",
        "Built by",
        "Date",
        "pr1",
    ] {
        assert!(all.contains(part), "missing {part}\n{all}");
    }
    // Esc leaves the details first, then the page.
    press(&mut app, KeyCode::Esc);
    assert_eq!(page(&app), "v1");
    press(&mut app, KeyCode::Esc);
    assert!(app.overlays.is_empty());
}

#[test]
fn a_page_is_short_before_m() {
    let (_ws, mut app) = demo();
    for id in IDS {
        app.open(id);
        let text = screen(&mut app, (160, 48));
        let rows: Vec<&str> = text.lines().collect();
        // The window is the one 84 cells wide, in the middle.
        let inside = |row: &str| row.chars().skip(38).take(83).collect::<String>();
        let top = rows.iter().position(|r| r.contains(&format!("{id} ┐")));
        let top = top.unwrap_or_else(|| panic!("no window for {id}\n{text}"));
        let page = rows[top + 1..].iter().map(|r| inside(r));
        let page = page.take_while(|r| !r.contains('└'));
        let words = |r: String| {
            let words = r.split_whitespace().map(str::to_string).collect::<Vec<_>>();
            words
                .iter()
                .filter(|w| w.contains(char::is_alphanumeric))
                .count()
        };
        let words: usize = page.map(words).sum();
        // The longest is a surprise: it carries two sentences of the session that found it.
        assert!(words <= 105, "{id} says {words} words\n{text}");
        app.overlays.clear();
    }
}

#[test]
fn a_page_longer_than_its_sheet_can_be_scrolled_to_the_end() {
    let (_ws, mut app) = demo();
    app.snap.proposals[0].reason = Some("word\n".repeat(5000));
    let id = app.snap.proposals[0].id.clone();
    app.open(&id);
    press(&mut app, KeyCode::Char('m'));
    screen(&mut app, (80, 24));
    press(&mut app, KeyCode::End);
    screen(&mut app, (80, 24));
}

#[test]
fn what_an_approval_lets_go_is_named_by_its_whole_hash() {
    let (_ws, mut app) = demo();
    let digest = |id: &str, app: &App| {
        app.snap.asks.iter().find_map(|a| match a {
            Ask::Approval(a) if a.id() == id => Some(a.digest().to_string()),
            _ => None,
        })
    };
    for id in ["r1", "a1"] {
        let digest = digest(id, &app).unwrap();
        app.open(id);
        let text = screen(&mut app, (120, 36));
        assert!(text.contains(&digest), "{id} hides {digest}\n{text}");
        app.overlays.clear();
    }
}

#[test]
fn pages_stack_and_escape_goes_back_one() {
    let (_ws, mut app) = demo();
    app.go(View::Feed);
    app.open("v1");
    app.open("b1");
    assert_eq!(page(&app), "b1");
    assert!(screen(&mut app, (120, 36)).contains("b1 ┐"));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_ne!(page(&app), "b1");
    assert_eq!(app.overlays.len(), 3);
    screen(&mut app, (120, 36));
    press(&mut app, KeyCode::Esc);
    assert_eq!(page(&app), "b1");
    press(&mut app, KeyCode::Esc);
    assert_eq!(page(&app), "v1");

    // A leg has one page, in its own view, and Esc comes back from it.
    screen(&mut app, (120, 36));
    press(&mut app, KeyCode::Enter);
    assert_eq!((app.view, app.overlays.len()), (View::Legs, 0));
    assert_eq!(hx_tui::ui::focused_id(&app).as_deref(), Some("l1"));
    screen(&mut app, (120, 36));
    press(&mut app, KeyCode::Esc);
    assert_eq!((app.view, page(&app)), (View::Feed, "v1".to_string()));
    press(&mut app, KeyCode::Esc);
    assert!(app.overlays.is_empty());

    app.open("v1");
    app.open("b1");
    press(&mut app, KeyCode::Char('q'));
    assert!(app.overlays.is_empty() && !app.quit);
}

#[test]
fn neighbours_open_with_a_click_and_a_click_beside_goes_back() {
    let (_ws, mut app) = demo();
    app.open("v1");
    screen(&mut app, (160, 48));
    click_on(&mut app, |i| *i == Intent::Open("q1".into()));
    assert_eq!(page(&app), "q1");
    screen(&mut app, (160, 48));
    click(&mut app, 0, 47);
    assert_eq!(page(&app), "v1");
}

#[test]
fn a_page_leads_to_where_things_are_decided_and_writes_nothing() {
    let (ws, mut app) = demo();
    let before = events(&ws.home);
    app.open("pr1");
    press(&mut app, KeyCode::Char('d'));
    assert_eq!((app.view, app.overlays.len()), (View::Decide, 0));
    app.open("v1");
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(app.copy.as_deref(), Some("v1"));
    // A pin is armed, with its words in the footer, and only then done.
    app.open("q4");
    press(&mut app, KeyCode::Char('p'));
    assert!(app.overlays.is_empty());
    assert!(app.is_armed(|a| matches!(a, Act::Pin { question, off: false } if question == "q4")));
    assert_eq!(events(&ws.home), before);
    app.tick(0.2);
    press(&mut app, KeyCode::Enter);
    app.tick(0.2);
    assert_ne!(events(&ws.home), before);
    app.open("q4");
    assert!(screen(&mut app, (120, 36)).contains("unpin"));
}

#[test]
fn a_closed_form_is_reopened_with_a_reason_that_is_never_lost() {
    let (ws, mut app) = demo();
    let before = events(&ws.home);
    let reopen = Purpose::Reopen {
        target: "c27".into(),
    };
    app.open("c27");
    press(&mut app, KeyCode::Char('o'));
    assert!(app.is_composing(|p| *p == reopen));
    // Letters that are keys of the page are letters here.
    typed(&mut app, "quieter setup now");
    for size in SIZES {
        screen(&mut app, size);
    }
    assert!(screen(&mut app, (40, 12)).contains("quieter setup now"));
    press(&mut app, KeyCode::Esc);
    assert_eq!(page(&app), "c27");
    assert_eq!(app.draft(&reopen).unwrap().text(), "quieter setup now");
    // A click beside the page keeps it too, and leaves no editor behind.
    press(&mut app, KeyCode::Char('o'));
    screen(&mut app, (120, 36));
    click(&mut app, 0, 35);
    assert!(app.composer.is_none() && app.draft(&reopen).is_some());
    assert_eq!(events(&ws.home), before);

    press(&mut app, KeyCode::Char('o'));
    press(&mut app, KeyCode::Enter);
    app.tick(0.2);
    let after = events(&ws.home);
    assert!(after.len() > before.len() && after.contains("quieter setup now"));
    assert!(app.composer.is_none());

    // It is open now, so there is nothing left to reopen.
    app.open("c27");
    press(&mut app, KeyCode::Char('o'));
    assert!(app.composer.is_none());
}

#[test]
fn a_reopening_without_a_reason_writes_nothing() {
    let (ws, mut app) = demo();
    let before = events(&ws.home);
    app.open("c27");
    press(&mut app, KeyCode::Char('o'));
    typed(&mut app, "  ");
    press(&mut app, KeyCode::Enter);
    app.tick(0.7);
    press(&mut app, KeyCode::Enter);
    app.tick(0.2);
    assert_eq!(events(&ws.home), before);
}

#[test]
fn an_armed_act_is_not_taken_by_an_open_editor() {
    let (ws, mut app) = demo();
    let before = events(&ws.home);
    app.open("c27");
    press(&mut app, KeyCode::Char('o'));
    typed(&mut app, "half a reason");
    chord(&mut app, 'p', KeyModifiers::CONTROL);
    typed(&mut app, "pause");
    press(&mut app, KeyCode::Enter);
    assert!(app.is_armed(|a| *a == Act::Pause));
    assert!(app.composer.is_none(), "Enter would send the text");
    press(&mut app, KeyCode::Esc);
    assert_eq!(events(&ws.home), before);
    // Going to the view that is already there does not leave the editor open unseen.
    app.open("c27");
    press(&mut app, KeyCode::Char('o'));
    chord(&mut app, 'p', KeyModifiers::CONTROL);
    typed(&mut app, "range");
    press(&mut app, KeyCode::Enter);
    assert!(app.overlays.is_empty() && app.composer.is_none());
}

#[test]
fn unknown_and_hostile_text_is_only_text() {
    let (ws, mut app) = demo();
    app.open("v999");
    assert!(app.overlays.is_empty() && app.note.is_some());
    app.open("");
    app.open("' OR 1=1 --");
    app.open("%");
    assert!(app.overlays.is_empty());

    let mut ledger = Ledger::open(&ws.home).unwrap();
    let long = format!(
        "\u{1b}[31mred {} {}",
        "漢字の長い説明".repeat(40),
        "word ".repeat(300)
    );
    append(
        &mut ledger,
        "question.created",
        "owner",
        json!({
            "id": "q90", "kind": "build", "statement": long, "class": "private",
            "origin": "owner", "goal": "g1", "base": "b1", "card_allowance": 3
        }),
    );
    // Many neighbours around one base.
    for i in 100..145 {
        append(
            &mut ledger,
            "question.created",
            "owner",
            json!({
                "id": format!("q{i}"), "kind": "build", "statement": format!("Try number {i}"),
                "class": "private", "origin": "owner", "goal": "g1", "base": "b1",
                "card_allowance": 3
            }),
        );
    }
    drop(ledger);
    app.refresh();
    app.open("q90");
    for size in SIZES {
        assert!(!screen(&mut app, size).contains('\u{1b}'));
    }
    app.overlays.clear();
    app.open("g1");
    for size in SIZES {
        screen(&mut app, size);
    }
    let short = read_through(&mut app, (80, 24));
    assert!(short.contains("and ") && !short.contains("q144"), "{short}");
    press(&mut app, KeyCode::Char('m'));
    let all = read_through(&mut app, (80, 24));
    assert!(all.contains("q100") && all.contains("q144"), "{all}");
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Home);
    screen(&mut app, (80, 24));
    app.overlays.clear();
    for size in SIZES {
        find(&mut app, "漢字 q");
        screen(&mut app, size);
        app.overlays.clear();
    }
}

// ----------------------------------------------------------------- embargo

/// A verdict on the sealed leg, a leg whose series is still open, and a break leg.
fn seal_more(home: &Path) {
    let mut ledger = Ledger::open(home).unwrap();
    let base = sha256_hex(b"demo-base-artifact-v1");
    let built = sha256_hex(b"art-l5-embargoed");
    let lock = sha256_hex(b"demo-judge-lock-v1");
    append(
        &mut ledger,
        "artifact.built",
        "bench",
        json!({
            "hash": built, "commit": "a1b2c3d4e5f61005", "use": "candidate", "exact": true,
            "toolchain": "rustc", "flags": "-O3"
        }),
    );
    let series = |id: &str, q: &str, leg: &str| {
        json!({
            "id": id, "use": "candidate", "question": q, "leg": leg, "base": "b1",
            "base_artifact": base, "artifact": built, "evaluator_id": "eval-1",
            "protocol_version": 1, "judge_lock": lock
        })
    };
    let question = |id: &str, kind: &str, statement: &str| {
        json!({
            "id": id, "kind": kind, "statement": statement, "class": "private",
            "origin": "owner", "goal": "g1", "base": "b1", "card_allowance": 3
        })
    };
    let leg = |id: &str, q: &str| {
        json!({
            "id": id, "question": q, "purpose": "work", "family": "claude",
            "provider": "claude", "model": "claude-opus-4-6", "tool_version": "1.0",
            "base": "b1", "commit": "a1b2c3d4e5f60001"
        })
    };
    append(
        &mut ledger,
        "series.opened",
        "bench",
        series("s5", "q5", "l5"),
    );
    append(
        &mut ledger,
        "verdict.recorded",
        "bench",
        json!({
            "id": "v5", "series": "s5", "outcome": "accepted", "mean": 0.99, "se": 0.01,
            "jobs_used": 4, "jobs": ["j1"], "plan": {}, "protocol_version": 1,
            "judge_lock": lock, "origin": "measured", "rung": "local"
        }),
    );
    append(
        &mut ledger,
        "question.created",
        "owner",
        question("q6", "build", "Open series blind check"),
    );
    append(&mut ledger, "leg.started", "runner", leg("l6", "q6"));
    append(
        &mut ledger,
        "leg.ended",
        "runner",
        json!({"id": "l6", "state": "closed", "end_class": "DONE", "commit": "a1b2c3d4e5f61006"}),
    );
    append(
        &mut ledger,
        "series.opened",
        "bench",
        series("s6", "q6", "l6"),
    );
    append(
        &mut ledger,
        "question.created",
        "owner",
        question("q7", "break", "Break attempt secret"),
    );
    append(&mut ledger, "leg.started", "runner", leg("l7", "q7"));
    // Nothing but its leg says that this series is a break attempt.
    let mut hidden = series("s7", "q7", "l7");
    hidden.as_object_mut().unwrap().remove("question");
    append(&mut ledger, "series.opened", "bench", hidden);
    append(
        &mut ledger,
        "verdict.recorded",
        "bench",
        json!({
            "id": "v7", "series": "s7", "outcome": "accepted", "mean": 0.98, "se": 0.01,
            "jobs_used": 4, "jobs": ["j1"], "plan": {}, "protocol_version": 1,
            "judge_lock": lock, "origin": "measured", "rung": "local"
        }),
    );
}

#[test]
fn a_sealed_record_says_only_that_it_is_sealed() {
    let (ws, mut app) = demo();
    seal_more(&ws.home);
    app.refresh();
    app.go(View::System);
    app.tick(1.0);
    for id in ["l5", "c3", "v5", "l6"] {
        app.open(id);
        for size in SIZES {
            let text = screen(&mut app, size);
            assert!(!text.contains("0.99"), "{id} leaks its value");
            assert!(SECRETS.iter().all(|s| !text.contains(s)), "{id} leaks");
        }
        let text = screen(&mut app, (160, 48));
        assert!(text.contains("Sealed until the judge has ruled"), "{id}");
        assert!(!text.contains("Rests on"), "{id} names neighbours");
        assert!(!text.contains("real gain"), "{id} tells its outcome");
        app.overlays.clear();
    }
    // Around them: counted, never named.
    for id in ["q5", "q6", "b1", "g1"] {
        app.open(id);
        press(&mut app, KeyCode::Char('m'));
        let text = read_through(&mut app, (80, 24));
        for leak in ["0.99", "v5", "l5 ", "c3 ", SECRETS[0], SECRETS[1]] {
            assert!(!text.contains(leak), "{id} shows {leak}\n{text}");
        }
        app.overlays.clear();
    }
    app.open("q5");
    assert!(screen(&mut app, (120, 36)).contains("sealed until the judge has ruled"));
}

#[test]
fn a_break_attempt_does_not_exist_here() {
    let (ws, mut app) = demo();
    seal_more(&ws.home);
    app.refresh();
    for id in ["l7", "q7", "v7"] {
        app.open(id);
        assert!(app.overlays.is_empty(), "{id} has a page");
    }
    app.note = None;
    app.open("g1");
    press(&mut app, KeyCode::Char('m'));
    let around = read_through(&mut app, (120, 36));
    assert!(
        !around.contains("Break attempt") && !around.contains("q7"),
        "{around}"
    );
    app.overlays.clear();
    find(&mut app, "break attempt");
    assert!(!screen(&mut app, (160, 48)).contains("secret"));
}

#[test]
fn the_palette_finds_nothing_that_is_sealed() {
    let (ws, mut app) = demo();
    seal_more(&ws.home);
    app.refresh();
    for text in [
        "secret", "embargo", "leak", "fusion", "l5", "c3", "v5", "l6", "0.99", "gain",
    ] {
        find(&mut app, text);
        for size in SIZES {
            for _ in 0..12 {
                let seen = screen(&mut app, size);
                assert!(SECRETS.iter().all(|s| !seen.contains(s)), "{text} leaks");
                let below = seen.replacen(&format!("› {text}"), "", 1);
                assert!(!below.contains("0.99"), "{text} leaks a value\n{seen}");
                press(&mut app, KeyCode::Down);
            }
            press(&mut app, KeyCode::PageUp);
        }
        app.overlays.clear();
    }
    find(&mut app, "l5");
    let seen = screen(&mut app, (160, 48));
    assert!(seen.contains("Sealed until the judge has ruled"), "{seen}");
}

// ----------------------------------------------------------------- palette

#[test]
fn the_palette_goes_opens_and_arms_but_never_writes() {
    let (ws, mut app) = demo();
    let before = events(&ws.home);
    app.go(View::System);
    find(&mut app, "cockpit");
    press(&mut app, KeyCode::Enter);
    assert_eq!((app.view, app.overlays.len()), (View::Range, 0));

    find(&mut app, "cache tiling");
    assert!(screen(&mut app, (120, 36)).contains("+0.42"));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.range.pool.as_deref(), Some("cache_tiling"));

    find(&mut app, "V2");
    press(&mut app, KeyCode::Enter);
    assert_eq!(page(&app), "v2");
    app.overlays.clear();
    // Not in any list of the screen, but in the ledger.
    find(&mut app, "p1");
    assert!(screen(&mut app, (120, 36)).contains("Open p1"));
    press(&mut app, KeyCode::Enter);
    assert_eq!(page(&app), "p1");
    app.overlays.clear();

    let arms: [(&str, Test); 6] = [
        ("lease", |a| *a == Act::Lease { hours: 12 }),
        ("end lease", |a| *a == Act::EndLease),
        ("pause", |a| *a == Act::Pause),
        ("drain", |a| *a == Act::Drain),
        ("strategist off", |a| {
            matches!(a, Act::StrategistOn { on: false, .. })
        }),
        ("one more", |a| matches!(a, Act::Fleet { .. })),
    ];
    for (text, test) in arms {
        find(&mut app, text);
        press(&mut app, KeyCode::Enter);
        assert!(app.is_armed(test), "{text} armed {:?}", app.armed);
        assert!(app.overlays.is_empty(), "the footer is hidden after {text}");
        press(&mut app, KeyCode::Esc);
        assert!(app.armed.is_none());
    }
    find(&mut app, "stop");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(
        app.overlays[..],
        [Overlay::Stop { clear: false, .. }]
    ));
    press(&mut app, KeyCode::Enter);
    assert!(!ws.home.join("STOP").exists());
    app.overlays.clear();
    assert_eq!(events(&ws.home), before);

    // And what is armed is what then happens.
    find(&mut app, "pause");
    press(&mut app, KeyCode::Enter);
    app.tick(0.7);
    press(&mut app, KeyCode::Enter);
    app.tick(0.2);
    assert!(app.snap.status.as_ref().unwrap().controls.paused);
    find(&mut app, "pause");
    assert!(screen(&mut app, (120, 36)).contains("Resume"));
}

#[test]
fn the_query_is_edited_like_any_line_and_chords_are_not_letters() {
    let (_ws, mut app) = demo();
    chord(&mut app, 'p', KeyModifiers::CONTROL);
    typed(&mut app, "lease now");
    chord(&mut app, 'x', KeyModifiers::ALT);
    chord(&mut app, 'g', KeyModifiers::CONTROL);
    assert_eq!(query(&app), "lease now");
    chord(&mut app, 'w', KeyModifiers::CONTROL);
    assert_eq!(query(&app).trim_end(), "lease");
    chord(&mut app, 'u', KeyModifiers::CONTROL);
    assert_eq!(query(&app), "");
    app.paste("scratch\nalign");
    assert_eq!(query(&app), "scratch align");
    press(&mut app, KeyCode::Esc);
    assert!(app.overlays.is_empty());
}

#[test]
fn every_line_of_the_palette_can_be_reached_and_clicked() {
    let (_ws, mut app) = demo();
    for size in SIZES {
        press(&mut app, KeyCode::Char(':'));
        press(&mut app, KeyCode::End);
        let text = screen(&mut app, size);
        if size.1 >= 12 {
            assert!(
                text.contains("Leave"),
                "the last line is out of sight\n{text}"
            );
        }
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::PageUp);
        screen(&mut app, size);
        app.overlays.clear();
    }
    find(&mut app, "cache");
    screen(&mut app, (120, 36));
    // The third line is a record.
    let rows: Vec<_> = app
        .hits()
        .iter()
        .filter(|(_, i)| matches!(i, Intent::Press(KeyCode::F(_))))
        .map(|(r, _)| (r.x, r.y))
        .collect();
    click(&mut app, rows[2].0, rows[2].1);
    page(&app);
}

#[test]
fn one_more_leg_never_means_fewer() {
    let (_ws, mut app) = demo();
    app.snap.fleet.max_total_legs = 20;
    find(&mut app, "allow legs");
    let text = screen(&mut app, (120, 36));
    assert!(text.contains("Allow 19 legs, one fewer"), "{text}");
    assert!(
        !text.contains("Allow 16") && !text.contains("Allow 21"),
        "{text}"
    );
}

#[test]
fn a_draft_survives_the_palette() {
    let (_ws, mut app) = demo();
    app.go(View::Strategist);
    app.compose(Purpose::Talk);
    typed(&mut app, "what about the allocator");
    chord(&mut app, 'p', KeyModifiers::CONTROL);
    typed(&mut app, "lease");
    press(&mut app, KeyCode::Enter);
    let draft = app.draft(&Purpose::Talk).unwrap();
    assert_eq!(draft.text(), "what about the allocator");
}

// -------------------------------------------------------------------- help

#[test]
fn help_lists_the_keys_of_the_screen_in_front() {
    let (_ws, mut app) = demo();
    for view in View::ALL {
        app.go(view);
        press(&mut app, KeyCode::Char('?'));
        for size in SIZES {
            screen(&mut app, size);
        }
        for size in [(160, 48), (40, 12)] {
            let all = read_through(&mut app, size);
            for part in [
                view.label(),
                "Everywhere",
                "find or do",
                "Words",
                "surprise",
            ] {
                assert!(all.contains(part), "{view:?} at {size:?} lacks {part}");
            }
            press(&mut app, KeyCode::Home);
        }
        // One key closes it, however far it was scrolled.
        press(&mut app, KeyCode::PageDown);
        press(&mut app, KeyCode::Esc);
        assert!(app.overlays.is_empty());
    }
    app.open("pr1");
    press(&mut app, KeyCode::Char('?'));
    let text = screen(&mut app, (80, 24));
    assert!(text.contains("open what it names") && !text.contains("Everywhere"));
    assert!(text.contains("decide"), "{text}");
    click(&mut app, 0, 23);
    assert_eq!(page(&app), "pr1");
}

#[test]
fn the_log_keeps_every_message_the_newest_first() {
    let (_ws, mut app) = demo();
    press(&mut app, KeyCode::Char('!'));
    assert!(screen(&mut app, (80, 24)).contains("Nothing was said yet"));
    press(&mut app, KeyCode::Esc);
    for i in 0..40 {
        app.say(
            Tone::Fail,
            format!("refusal {i:02} 漢字 {}", "why ".repeat(30)),
        );
    }
    press(&mut app, KeyCode::Char('!'));
    for size in SIZES {
        screen(&mut app, size);
    }
    let first = screen(&mut app, (80, 24));
    assert!(first.contains("refusal 39") && !first.contains("refusal 00"));
    press(&mut app, KeyCode::End);
    let last = screen(&mut app, (80, 24));
    assert!(last.contains("refusal 00"), "{last}");
    press(&mut app, KeyCode::Char('!'));
    assert!(app.overlays.is_empty());
}

// -------------------------------------------------------------------- stop

#[test]
fn stop_asks_first_and_enter_does_nothing() {
    let (ws, mut app) = demo();
    let file = ws.home.join("STOP");
    press(&mut app, KeyCode::Char('S'));
    for size in SIZES {
        let text = screen(&mut app, size);
        if size.1 >= 12 {
            assert!(text.contains("Stop everything?"), "{text}");
            assert!(text.contains("Nothing starts until"), "{text}");
            assert!(text.contains("y stop everything"), "{text}");
            assert!(text.contains("esc leave it"), "{text}");
        }
    }
    press(&mut app, KeyCode::Enter);
    assert!(!file.exists());
    press(&mut app, KeyCode::Esc);
    assert!(!file.exists() && app.overlays.is_empty());

    press(&mut app, KeyCode::Char('S'));
    press(&mut app, KeyCode::Char('y'));
    app.tick(0.2);
    assert!(file.exists());
    assert!(app.snap.status.as_ref().unwrap().controls.stop_file_present);
    assert!(screen(&mut app, (80, 24)).contains("STOPPED"));

    press(&mut app, KeyCode::Char('S'));
    for size in SIZES {
        let text = screen(&mut app, size);
        if size.1 >= 12 {
            assert!(text.contains("Clear the stop?"), "{text}");
            assert!(text.contains("y clear it"), "{text}");
            assert!(text.contains("esc stay stopped"), "{text}");
        }
    }
    press(&mut app, KeyCode::Char('y'));
    app.tick(0.2);
    assert!(file.exists(), "a pasted word must not clear it");
    app.tick(0.7);
    press(&mut app, KeyCode::Char('y'));
    app.tick(0.2);
    assert!(!file.exists());
    assert!(!app.snap.status.as_ref().unwrap().controls.stop_file_present);
}

#[test]
fn the_stop_question_says_what_becomes_of_running_work() {
    let (ws, mut app) = demo();
    let _running = SupervisorLock::acquire(&ws.home).unwrap();
    app.refresh();
    press(&mut app, KeyCode::Char('S'));
    for size in [(80, 24), (40, 12)] {
        let text = screen(&mut app, size);
        for part in [
            "1 leg ends within 30",
            "A running job is cancelled",
            "Nothing starts until",
            "y stop everything",
        ] {
            assert!(text.contains(part), "missing {part}\n{text}");
        }
    }
}

#[test]
fn the_stop_question_follows_the_disk_and_names_what_else_it_ends() {
    let (ws, mut app) = demo();
    find(&mut app, "pause");
    press(&mut app, KeyCode::Enter);
    app.tick(0.7);
    press(&mut app, KeyCode::Enter);
    app.tick(0.2);
    // Stopped from another terminal, after the last reading.
    fs::write(ws.home.join("STOP"), "").unwrap();
    press(&mut app, KeyCode::Char('S'));
    let text = screen(&mut app, (40, 12));
    assert!(text.contains("Clear the stop?"), "{text}");
    assert!(text.contains("The pause you set ends with it"), "{text}");
    screen(&mut app, (80, 24));
    click_on(&mut app, |i| *i == Intent::Press(KeyCode::Esc));
    assert!(app.overlays.is_empty() && ws.home.join("STOP").exists());
    press(&mut app, KeyCode::Char('S'));
    screen(&mut app, (80, 24));
    click_on(&mut app, |i| *i == Intent::Press(KeyCode::Char('y')));
    app.tick(0.7);
    assert!(ws.home.join("STOP").exists(), "half of a double click");
    screen(&mut app, (80, 24));
    click_on(&mut app, |i| *i == Intent::Press(KeyCode::Char('y')));
    app.tick(0.2);
    assert!(!ws.home.join("STOP").exists());
    assert!(!app.snap.status.as_ref().unwrap().controls.paused);
}

// ----------------------------------------------------------------- welcome

#[test]
fn a_home_without_a_ledger_says_how_to_begin() {
    let (dir, mut app) = nowhere();
    for motion in [false, true] {
        app.motion = motion;
        for size in SIZES {
            let text = screen(&mut app, size);
            if size.1 >= 12 {
                assert!(text.contains("hx tui --demo"), "{size:?}\n{text}");
                assert!(text.contains("hx goal new --from-pack"), "{size:?}\n{text}");
                assert!(text.contains("No ledger yet at"), "{size:?}\n{text}");
            }
        }
    }
    let name = dir
        .path()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(screen(&mut app, (120, 36)).contains(&format!("{name}/ledger")));
    for c in ['?', '!', ':'] {
        press(&mut app, KeyCode::Char(c));
        for size in SIZES {
            screen(&mut app, size);
        }
        press(&mut app, KeyCode::Esc);
        assert!(app.overlays.is_empty());
    }
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(app.copy.as_deref(), Some("hx goal new goal.toml"));
    press(&mut app, KeyCode::Char('p'));
    assert_eq!(app.copy.as_deref(), Some("hx goal new --from-pack"));
    press(&mut app, KeyCode::Char('d'));
    assert!(app.demo_wanted);
}

#[test]
fn nothing_can_be_written_before_there_is_a_ledger() {
    let (dir, mut app) = nowhere();
    for text in ["lease", "pause", "drain", "stop"] {
        chord(&mut app, 'p', KeyModifiers::CONTROL);
        typed(&mut app, text);
        press(&mut app, KeyCode::Enter);
        app.overlays.clear();
        app.tick(0.2);
        press(&mut app, KeyCode::Enter);
        app.tick(0.2);
        assert!(app.armed.is_none());
        assert!(!dir.path().join("ledger").exists(), "{text} made a ledger");
        assert!(!dir.path().join("STOP").exists());
    }
    chord(&mut app, 'p', KeyModifiers::CONTROL);
    typed(&mut app, "lease");
    press(&mut app, KeyCode::Enter);
    assert!(screen(&mut app, (80, 24)).contains("no ledger here yet"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn a_double_click_never_stops_and_never_confirms() {
    for size in [(40, 12), (60, 24), (160, 48)] {
        let (ws, mut app) = demo();
        find(&mut app, "stop everything");
        screen(&mut app, size);
        let at =
            app.hits().iter().rev().find_map(|(r, i)| {
                matches!(i, Intent::Select(_)).then_some((r.x + r.width / 2, r.y))
            });
        let at = at.expect("a row of the palette");
        for _ in 0..2 {
            click(&mut app, at.0, at.1);
            app.tick(0.1);
            screen(&mut app, size);
        }
        assert!(!ws.home.join("STOP").exists(), "{size:?}");
    }
}
