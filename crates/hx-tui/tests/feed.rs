//! The feed: what it shows, what it must never show, and what its keys do.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use hx_core::{sha256_hex, FeedItem, Ledger};
use hx_tui::app::{App, Intent, Overlay, View};
use hx_tui::demo::DemoWorkspace;
use hx_tui::{text, theme, ui};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::Terminal;
use serde_json::{json, Value};
use tempfile::TempDir;

const SIZES: [(u16, u16); 5] = [(160, 48), (120, 36), (80, 24), (60, 20), (40, 12)];

fn frame(app: &mut App, (w, h): (u16, u16)) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| ui::render(f, app)).unwrap();
    term.backend().buffer().clone()
}

fn rows(buf: &Buffer) -> Vec<String> {
    let row = |y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
    (0..buf.area.height).map(row).collect()
}

fn show(app: &mut App, size: (u16, u16)) -> String {
    rows(&frame(app, size)).join("\n")
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn keys(app: &mut App, text: &str) {
    text.chars().for_each(|c| press(app, KeyCode::Char(c)));
}

fn click(app: &mut App, wanted: &Intent) {
    let (at, _) = app.hits().iter().find(|(_, i)| i == wanted).expect("drawn");
    let (column, row) = (at.x, at.y);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
}

/// Where the row of a record is drawn.
fn hit(app: &App, id: &str) -> Rect {
    let row = Intent::Select(id.to_string());
    app.hits().iter().find(|(_, i)| *i == row).expect(id).0
}

fn feed(demo: &DemoWorkspace) -> App {
    let mut app = App::inline(demo.home.clone(), true);
    press(&mut app, KeyCode::Char('2'));
    assert_eq!(app.view, View::Feed);
    frame(&mut app, SIZES[0]);
    app
}

fn chosen(app: &App) -> String {
    ui::focused_id(app).unwrap_or_default()
}

/// Colour of the first cell of `text` on the first row that holds it.
fn color_of(buf: &Buffer, text: &str) -> Color {
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let end = (x + text.chars().count() as u16).min(buf.area.width);
            let here: String = (x..end).map(|x| buf[(x, y)].symbol()).collect();
            if here == text {
                return buf[(x, y)].fg;
            }
        }
    }
    panic!("{text:?} is not drawn");
}

fn item(id: &str, kind: &str, details: Value) -> FeedItem {
    FeedItem {
        ts: chrono::Utc::now().to_rfc3339(),
        kind: kind.to_string(),
        record_id: id.to_string(),
        goal_id: None,
        summary: format!("Statement of {id}"),
        details,
    }
}

fn verdict(id: &str, outcome: &str, mean: f64, more: Value) -> FeedItem {
    let mut d = json!({
        "outcome": outcome, "mean": mean, "se": 0.05, "jobs_used": 4, "origin": "measured",
        "use": "candidate", "asked": format!("Statement of {id}"),
    });
    for (k, v) in more.as_object().unwrap() {
        d[k] = v.clone();
    }
    item(id, "verdict", d)
}

fn seed(ledger: &mut Ledger, event: &str, by: &str, data: Value) {
    ledger.append(event, by, data).unwrap();
}

#[test]
fn it_draws_at_every_size_with_and_without_data() {
    let demo = DemoWorkspace::create().unwrap();
    let empty = TempDir::new().unwrap();
    let mut ledger = Ledger::open(empty.path()).unwrap();
    let state = json!({"state": "idle"});
    seed(&mut ledger, "heartbeat.sent", "supervisor", state);
    drop(ledger);
    for motion in [true, false] {
        for size in SIZES {
            let mut app = App::inline(demo.home.clone(), true);
            app.motion = motion;
            app.go(View::Feed);
            for code in "jjfjj/v2".chars().map(KeyCode::Char).chain([
                KeyCode::Enter,
                KeyCode::Esc,
                KeyCode::End,
                KeyCode::PageUp,
                KeyCode::Home,
            ]) {
                press(&mut app, code);
                app.tick(0.1);
                let text = show(&mut app, size);
                let sealed = text.contains("2 records are sealed");
                assert!(sealed, "{size:?} {code:?}\n{text}");
            }
            let mut app = App::inline(empty.path().to_path_buf(), false);
            app.motion = motion;
            app.go(View::Feed);
            for c in "jkfGg".chars() {
                press(&mut app, KeyCode::Char(c));
                frame(&mut app, size);
            }
            press(&mut app, KeyCode::Enter);
            let text = show(&mut app, size);
            assert!(text.contains("No result yet."), "{size:?}\n{text}");
            assert!(!text.contains("sealed"), "nothing is held back");
        }
    }
}

/// A sealed leg with a verdict and claims of its own, one whose series has no ruling yet, and a
/// `break` leg: none of them may be read in the feed.
fn seal_more(demo: &DemoWorkspace) {
    let mut ledger = Ledger::open(&demo.home).unwrap();
    let l = &mut ledger;
    let base = sha256_hex(b"demo-base-artifact-v1");
    let art = sha256_hex(b"art-l5-embargoed");
    let lock = sha256_hex(b"demo-judge-lock-v1");
    seed(
        l,
        "artifact.built",
        "bench",
        json!({
            "hash": art, "commit": "a1b2c3d4e5f61005", "use": "candidate", "exact": true,
            "toolchain": "rustc", "flags": "-O3",
        }),
    );
    let series = |id: &str, q: &str, leg: &str| {
        json!({
            "id": id, "use": "candidate", "question": q, "leg": leg, "base": "b1",
            "base_artifact": base, "artifact": art, "evaluator_id": "eval-1",
            "protocol_version": 1, "judge_lock": lock,
        })
    };
    let question = |id: &str, kind: &str, statement: &str| {
        json!({
            "id": id, "kind": kind, "statement": statement, "class": "private",
            "origin": "owner", "goal": "g1", "base": "b1", "card_allowance": 3,
        })
    };
    let start = |id: &str, q: &str| {
        json!({
            "id": id, "question": q, "purpose": "work", "family": "claude", "provider": "claude",
            "model": "claude-opus-4-6", "tool_version": "1.0", "base": "b1",
            "commit": "a1b2c3d4e5f60001",
        })
    };
    let card = |id: &str, leg: &str, statement: &str| {
        json!({
            "id": id, "kind": "card", "statement": statement, "origin": "derived", "leg": leg,
            "base": "b1", "class": "private",
        })
    };
    let ended = |id: &str| json!({"id": id, "state": "closed", "end_class": "DONE"});
    seed(l, "series.opened", "bench", series("s5", "q5", "l5"));
    seed(
        l,
        "verdict.recorded",
        "bench",
        json!({
            "id": "v5", "series": "s5", "outcome": "accepted", "mean": 0.99, "se": 0.01,
            "jobs_used": 4, "jobs": ["j1"], "plan": {}, "protocol_version": 1, "judge_lock": lock,
            "origin": "measured", "rung": "local",
        }),
    );
    seed(
        l,
        "claim.added",
        "runner",
        card("c50", "l5", "SECRET_UNMARKED_CARD"),
    );
    seed(
        l,
        "question.created",
        "owner",
        question("q6", "build", "SECRET_OPEN_SERIES"),
    );
    seed(l, "leg.started", "runner", start("l6", "q6"));
    seed(l, "leg.ended", "runner", ended("l6"));
    seed(l, "series.opened", "bench", series("s6", "q6", "l6"));
    seed(
        l,
        "claim.added",
        "runner",
        card("c60", "l6", "SECRET_CARD_OF_AN_OPEN_SERIES"),
    );
    seed(
        l,
        "question.created",
        "owner",
        question("q7", "break", "SECRET_BREAK"),
    );
    seed(l, "leg.started", "runner", start("l7", "q7"));
    seed(l, "leg.ended", "runner", ended("l7"));
    seed(
        l,
        "claim.added",
        "runner",
        card("c70", "l7", "SECRET_BREAK_CARD"),
    );
}

#[test]
fn sealed_and_break_records_never_show_whatever_is_filtered_or_searched() {
    let demo = DemoWorkspace::create().unwrap();
    seal_more(&demo);
    let app = feed(&demo);
    assert!(app.snap.sealed >= 2, "the demo holds back a leg and a card");
    let hidden = ["l5", "v5", "c3", "c50", "l6", "c60", "l7", "c70"];
    for i in &app.snap.feed {
        assert!(!hidden.contains(&i.record_id.as_str()), "{}", i.record_id);
        let all = format!("{} {}", i.summary, i.details);
        assert!(!all.contains("SECRET"), "{all}");
        assert!(
            !all.contains("DO_NOT_LEAK") && !all.contains("0.99"),
            "{all}"
        );
    }

    let searches = [
        "", "l5", "v5", "c50", "secret", "fusion", "embargo", "0.99", "l6", "q6", "l7", "break",
        "gpt", "accepted", "surprise",
    ];
    for filter in 0..2 {
        for search in searches {
            let mut app = feed(&demo);
            keys(&mut app, &"f".repeat(filter));
            if !search.is_empty() {
                press(&mut app, KeyCode::Char('/'));
                keys(&mut app, search);
                press(&mut app, KeyCode::Enter);
            }
            for _ in 0..30 {
                let frame = show(&mut app, (160, 44));
                for word in ["SECRET", "DO_NOT_LEAK", "+0.99", "Break attempt"] {
                    assert!(!frame.contains(word), "{word}: filter {filter}, {search:?}");
                }
                assert!(frame.contains("sealed until the judge has ruled"));
                assert!(!hidden.contains(&chosen(&app).as_str()));
                press(&mut app, KeyCode::Down);
            }
        }
    }
}

#[test]
fn only_a_real_gain_wears_the_colour_of_gain() {
    let demo = DemoWorkspace::create().unwrap();
    let mut app = feed(&demo);
    keys(&mut app, "f");
    app.snap.read_at += 1.0;
    let price = |origin: &str, value: f64| json!({"value": value, "origin": origin, "stale": 1});
    app.snap.feed = vec![
        verdict("v900", "accepted", 0.42, json!({})),
        verdict("v901", "worse", -0.31, json!({})),
        verdict("v902", "unresolved", 0.11, json!({})),
        verdict("v903", "level", 0.04, json!({})),
        verdict("v904", "stopped", -0.02, json!({})),
        verdict("v905", "rider", 0.21, json!({})),
        verdict("v906", "accepted", 0.55, json!({"use": "panel"})),
        verdict("v907", "accepted", 0.61, json!({"use": "ceiling"})),
        item("c900", "price", price("read", 0.77)),
        item("c901", "price", price("guessed", 0.78)),
        item("c902", "price", price("measured", 0.79)),
        item("b9", "base_promoted", json!({"audit": "fail"})),
    ];
    let buf = frame(&mut app, (160, 48));
    assert_eq!(color_of(&buf, "+0.42"), theme::GAIN);
    // What is not a gain says so in words, and a size says how it is known.
    for words in [
        "a loss",
        "could not tell",
        "no gain",
        "dropped early",
        "not measurable",
        "a check",
        "at most +0.61",
        "at most +0.77",
        "Not measured",
        "at most +0.78",
        "A guess, not measured",
        "at most +0.79",
        "Measured on an older version",
        "audit failed",
    ] {
        assert_ne!(color_of(&buf, words), theme::GAIN, "{words}");
    }
    assert!(rows(&buf).join("\n").contains("1 real gain since you left"));
}

#[test]
fn a_leg_speaks_once_and_only_its_surprise_is_marked() {
    let demo = DemoWorkspace::create().unwrap();
    let leg = |id: &str, said: Value| item(id, "leg_outcome", json!({"surprises": said}));
    for size in SIZES {
        let mut app = feed(&demo);
        keys(&mut app, "f");
        app.snap.read_at += 1.0;
        app.snap.feed = vec![
            leg("l900", json!(["nobody saw it coming"])),
            verdict("v900", "accepted", 0.3, json!({"leg": "l900"})),
            // Working in the free lane is not a surprise.
            verdict(
                "v901",
                "level",
                0.0,
                json!({"leg": "l901", "unsteered": true}),
            ),
            leg("l901", json!([])),
            leg("l902", json!([])),
        ];
        let buf = frame(&mut app, size);
        let text = rows(&buf).join("\n");
        assert_eq!(text.matches('✦').count(), 1, "{size:?}\n{text}");
        assert_eq!(color_of(&buf, "✦"), theme::SURPRISE);
        for id in ["v900", "v901", "l902"] {
            hit(&app, id);
        }
        assert!(!text.contains("Statement of l900") && !text.contains("Statement of l901"));
        assert!(text.contains("not judged"));
    }
}

#[test]
fn news_does_not_move_what_is_being_read() {
    let demo = DemoWorkspace::create().unwrap();
    let news = |id: &str| {
        let mut ledger = Ledger::open(&demo.home).unwrap();
        let card = json!({
            "id": id, "kind": "card", "statement": format!("News {id}"), "origin": "derived",
            "leg": "l2", "base": "b1", "class": "private",
        });
        seed(&mut ledger, "claim.added", "runner", card);
    };
    let size = (120, 24);
    let mut app = feed(&demo);
    keys(&mut app, "f");
    // On the first row the list follows what comes in.
    news("c90");
    app.refresh();
    frame(&mut app, size);
    assert_eq!(chosen(&app), "c90");

    for _ in 0..12 {
        press(&mut app, KeyCode::Down);
    }
    frame(&mut app, size);
    let reading = chosen(&app);
    let before = hit(&app, &reading);
    news("c91");
    news("c92");
    app.refresh();
    frame(&mut app, size);
    assert_eq!(chosen(&app), reading);
    assert_eq!(hit(&app, &reading), before, "the row stays where it was");
    press(&mut app, KeyCode::Home);
    assert!(show(&mut app, size).contains("News c92"));
    assert_eq!(chosen(&app), "c92");
}

#[test]
fn keys_scroll_to_the_ends_and_stop_there() {
    let demo = DemoWorkspace::create().unwrap();
    for size in SIZES {
        let mut app = feed(&demo);
        let first = chosen(&app);
        for _ in 0..2 {
            press(&mut app, KeyCode::End);
            frame(&mut app, size);
            assert_eq!(chosen(&app), "b1", "the oldest record");
            hit(&app, "b1");
        }
        press(&mut app, KeyCode::Char('g'));
        press(&mut app, KeyCode::Up);
        frame(&mut app, size);
        assert_eq!(chosen(&app), first);
        hit(&app, &first);
    }
}

#[test]
fn the_search_filters_while_typing_and_is_kept_until_cleared() {
    let demo = DemoWorkspace::create().unwrap();
    let count = |app: &mut App| {
        frame(app, (160, 48));
        let rows = app.hits().iter();
        rows.filter(|(_, i)| matches!(i, Intent::Select(_))).count()
    };
    let mut app = feed(&demo);
    let all = count(&mut app);
    let find = |app: &mut App, words: &str| {
        press(app, KeyCode::Char('/'));
        keys(app, words);
        let live = count(app);
        press(app, KeyCode::Enter);
        assert_eq!(count(app), live, "{words}");
        assert!(show(app, (160, 48)).contains(&format!("/ {}", words.to_lowercase())));
        let first = chosen(app);
        press(app, KeyCode::Esc);
        assert_eq!(count(app), all, "esc clears {words}");
        (live, first)
    };
    // The verdict, and the closure that rests on it. Not `v2` for `v24`.
    assert_eq!(find(&mut app, "v24"), (2, "v24".to_string()));
    assert_eq!(find(&mut app, "v2").1, "v2");
    assert_eq!(find(&mut app, "hash probe").0, 3, "a pool");
    assert_eq!(find(&mut app, "a loss"), (1, "v22".to_string()));
    assert_eq!(
        find(&mut app, "GEMINI accepted").0,
        2,
        "a family and an outcome"
    );
    assert_eq!(find(&mut app, "robin hood"), (1, "v28".to_string()));
    assert_eq!(find(&mut app, "surprise"), (1, "v2".to_string()));
    assert_eq!(find(&mut app, "nothing like it").0, 0);

    keys(&mut app, "/probe");
    press(&mut app, KeyCode::Enter);
    keys(&mut app, "12");
    assert_eq!(count(&mut app), 3, "the search survives a look elsewhere");
}

#[test]
fn it_holds_results_until_everything_is_asked_for() {
    let demo = DemoWorkspace::create().unwrap();
    let mut app = feed(&demo);
    let results = show(&mut app, (160, 48));
    for words in ["at most", "closed", "a note", "Pin q4"] {
        assert!(!results.contains(words), "{words}\n{results}");
    }
    assert!(results.contains("builds on a new version"));
    keys(&mut app, "f");
    let all = show(&mut app, (160, 48));
    for words in ["at most +0.94", "closed", "a note"] {
        assert!(all.contains(words), "{words}\n{all}");
    }
    assert!(
        !all.contains("Pin q4"),
        "what waits for an answer is in Decide"
    );
    press(&mut app, KeyCode::Esc);
    assert_eq!(show(&mut app, (160, 48)), results);
}

#[test]
fn the_sentence_says_what_is_new_and_the_list_where_you_were() {
    let demo = DemoWorkspace::create().unwrap();
    let mut app = feed(&demo);
    let text = rows(&frame(&mut app, (160, 48)));
    let row = |w: &str| text.iter().position(|r| r.contains(w)).unwrap();
    assert!(row("3 real gains since you left, 14 h ago.") < row("+0.31"));
    assert!(row("+0.42") < row("You were here") && row("You were here") < row("+0.16"));

    let mut say = |seen: Option<f64>, feed: Vec<FeedItem>| {
        app.seen = seen;
        app.snap.read_at += 1.0;
        app.snap.feed = feed;
        show(&mut app, (160, 48))
    };
    let old = |mut i: FeedItem| {
        i.ts = "2020-01-01T00:00:00Z".to_string();
        i
    };
    let gain = || old(verdict("v900", "accepted", 0.3, json!({})));
    let two_hours_ago = Some(chrono::Utc::now().timestamp() as f64 - 7300.0);
    let text = say(two_hours_ago, vec![gain()]);
    assert!(text.contains("Nothing new since you left, 2 h ago."));
    assert!(!text.contains("You were here"));
    let note = item("c900", "card", json!({}));
    let text = say(two_hours_ago, vec![note, gain()]);
    assert!(text.contains("No new result since you left, 2 h ago."));
    let loss = verdict("v901", "worse", -0.3, json!({}));
    let text = say(two_hours_ago, vec![loss, gain()]);
    assert!(text.contains("No real gain since you left, 2 h ago."));
    assert!(text.contains("You were here"));
    // Never been here.
    let text = say(None, vec![gain()]);
    assert!(text.contains("1 real gain so far.") && !text.contains("You were here"));
}

#[test]
fn looking_around_writes_nothing() {
    let demo = DemoWorkspace::create().unwrap();
    let log = demo.home.join("ledger/events.jsonl");
    let before = std::fs::read(&log).unwrap();
    let mut app = feed(&demo);
    for c in "jjkkhlfFgGJKjoux/".chars() {
        press(&mut app, KeyCode::Char(c));
        frame(&mut app, (120, 36));
        app.tick(0.2);
    }
    assert!(app.armed.is_none());
    assert_eq!(std::fs::read(&log).unwrap(), before);
}

#[test]
fn enter_and_a_click_on_the_chosen_row_open_the_page_of_the_record() {
    let demo = DemoWorkspace::create().unwrap();
    let mut app = feed(&demo);
    let row = Intent::Select("v1".to_string());
    click(&mut app, &row);
    assert_eq!(chosen(&app), "v1");
    assert!(app.overlays.is_empty());
    frame(&mut app, (160, 48));
    click(&mut app, &row);
    assert!(matches!(&app.overlays[..], [Overlay::Record(s)] if s.id() == "v1"));

    let mut app = feed(&demo);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(&app.overlays[..], [Overlay::Record(s)] if s.id() == "v3"));
}

#[test]
fn text_from_a_leg_cannot_act_on_the_terminal() {
    let demo = DemoWorkspace::create().unwrap();
    let evil = "a\x1b]52;c;AAAA\x07b\u{9b}2J\tc\r\u{202e}日本語の長い文章".repeat(4);
    for size in SIZES {
        let mut app = feed(&demo);
        app.snap.read_at += 1.0;
        let mut verdict = verdict(
            "v900",
            "accepted",
            0.3,
            json!({"leg": "l900", "pool": evil}),
        );
        verdict.details["asked"] = json!(evil);
        let mut leg = item("l900", "leg_outcome", json!({"surprises": [evil]}));
        leg.summary = evil.clone();
        let form = json!({"killed_by": evil, "form": evil, "scope": evil, "depends_on": [evil]});
        app.snap.feed = vec![leg, verdict, item("c900", "closure", form)];
        for _ in 0..2 {
            let buf = frame(&mut app, size);
            assert!(
                buf.content.iter().all(|c| text::is_clean(c.symbol())),
                "{size:?}"
            );
            press(&mut app, KeyCode::Down);
        }
    }
}

#[test]
fn five_thousand_results_scroll_without_a_wait() {
    let demo = DemoWorkspace::create().unwrap();
    let mut app = feed(&demo);
    app.snap.read_at += 1.0;
    let outcomes = ["accepted", "worse", "level", "unresolved"];
    let now = app.now() as i64;
    app.snap.feed = (0..5000)
        .map(|i| {
            let more = json!({"pool": format!("pool_{}", i % 9), "leg": format!("l{i}")});
            let name = outcomes[i as usize % 4];
            let mut v = verdict(&format!("v{}", 5000 - i), name, 0.1, more);
            let at = chrono::DateTime::from_timestamp(now - i * 900, 0).unwrap();
            v.ts = at.to_rfc3339();
            v
        })
        .collect();
    frame(&mut app, (160, 48));
    let start = Instant::now();
    for _ in 0..100 {
        press(&mut app, KeyCode::PageDown);
        frame(&mut app, (160, 48));
    }
    let each = start.elapsed().as_secs_f64() / 100.0;
    println!("{:.1} ms a frame", each * 1000.0);
    // An unoptimised build on a busy machine: far above what it takes, far below a wait.
    assert!(each < 0.1, "{each} s a frame");
}
