//! The legs view: who is at work, what each page shows and keeps sealed, how a debrief starts.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use hx_core::{build_team_feed, sha256_hex, Ledger};
use hx_tui::actions::Act;
use hx_tui::app::{App, Intent, Purpose, View};
use hx_tui::data::load_leg_detail;
use hx_tui::demo::DemoWorkspace;
use hx_tui::ui;
use hx_tui::ui::legs::{self, Section};
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use serde_json::json;

const SIZES: [(u16, u16); 5] = [(160, 48), (120, 36), (80, 24), (60, 20), (40, 12)];
const SEALED: &str = "Sealed until the judge has ruled";

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn screen(app: &mut App, (w, h): (u16, u16)) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).expect("terminal");
    terminal.draw(|f| ui::render(f, app)).expect("draw");
    let buf = terminal.backend().buffer();
    let row = |y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>();
    (0..h).map(row).collect::<Vec<_>>().join("\n")
}

/// The view, past the dissolve of the view before.
fn view(demo: &DemoWorkspace, as_demo: bool) -> App {
    let mut app = App::inline(demo.home.clone(), as_demo);
    app.go(View::Legs);
    app.tick(0.2);
    app.tick(0.2);
    app
}

fn show(app: &mut App, leg: &str, section: Section) {
    legs::show(app, leg);
    app.legs.section = section;
}

fn events(demo: &DemoWorkspace) -> String {
    std::fs::read_to_string(demo.home.join("ledger/events.jsonl")).expect("events")
}

fn click(app: &mut App, at: Rect) {
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: at.x,
        row: at.y,
        modifiers: KeyModifiers::NONE,
    });
}

fn place(app: &App, wanted: &Intent) -> Option<Rect> {
    let hit = app.hits().iter().find(|(_, i)| i == wanted);
    hit.map(|(at, _)| *at)
}

fn append(ledger: &mut Ledger, kind: &str, by: &str, data: serde_json::Value) {
    ledger.append(kind, by, data).expect(kind);
}

fn ask(ledger: &mut Ledger, n: u32, kind: &str, statement: &str) {
    append(
        ledger,
        "question.created",
        "owner",
        json!({
            "id": format!("q{n}"), "kind": kind, "statement": statement, "class": "private",
            "origin": "owner", "goal": "g1", "base": "b1", "card_allowance": 3,
        }),
    );
}

fn start(ledger: &mut Ledger, n: u32, extra: serde_json::Value) {
    let mut data = json!({
        "id": format!("l{n}"), "question": format!("q{n}"), "purpose": "work", "family": "claude",
        "provider": "claude", "model": "claude-opus-4-6", "tool_version": "1.0", "base": "b1",
        "commit": "a1b2c3d4e5f60001",
    });
    let more = extra.as_object().expect("object").clone();
    data.as_object_mut().expect("object").extend(more);
    append(ledger, "leg.started", "runner", data);
}

fn end(ledger: &mut Ledger, n: u32, result: serde_json::Value) {
    let hash = ledger
        .store_blob(result.to_string().as_bytes())
        .expect("blob");
    append(
        ledger,
        "leg.ended",
        "runner",
        json!({
            "id": format!("l{n}"), "state": "closed", "end_class": "OK",
            "commit": "ffb2c3d4e5f60001", "result": hash,
        }),
    );
}

fn open_series(ledger: &mut Ledger, n: u32) {
    let artifact = sha256_hex(b"art-l5-embargoed");
    append(
        ledger,
        "artifact.built",
        "bench",
        json!({
            "hash": artifact, "commit": "a1b2c3d4e5f61005", "use": "candidate", "exact": true,
            "toolchain": "rustc", "flags": "-O3",
        }),
    );
    append(
        ledger,
        "series.opened",
        "bench",
        json!({
            "id": format!("s{n}"), "use": "candidate", "question": format!("q{n}"),
            "leg": format!("l{n}"), "base": "b1",
            "base_artifact": sha256_hex(b"demo-base-artifact-v1"), "artifact": artifact,
            "evaluator_id": "eval-1", "protocol_version": 1,
            "judge_lock": sha256_hex(b"demo-judge-lock-v1"),
        }),
    );
}

#[test]
fn every_page_of_every_leg_draws_at_every_size() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = view(&demo, true);
    let legs = app.snap.legs.clone();
    assert!(legs.len() > 10);
    for size in SIZES {
        for leg in &legs {
            for section in Section::ALL {
                show(&mut app, &leg.id, section);
                let frame = screen(&mut app, size);
                let first = leg.statement.split(' ').next().expect("a word");
                assert!(leg.sealed || frame.contains(first), "{section:?} {size:?}");
                for (at, _) in app.hits() {
                    assert!(at.right() <= size.0 && at.bottom() <= size.1, "{at:?}");
                }
            }
        }
    }
}

#[test]
fn the_sentence_says_who_works_and_what_keeps_the_others_away() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = view(&demo, true);
    let says = |app: &mut App, words: &[&str]| {
        let frame = screen(app, SIZES[0]);
        for w in words {
            assert!(frame.contains(w), "{w}\n{frame}");
        }
    };
    let down = "Nothing is at work: the harness is not running.";
    says(&mut app, &[down, "claude, left at work", "13 finished"]);
    let controls = |app: &mut App| {
        let status = app.snap.status.as_mut().expect("status");
        status.controls.supervisor_running = true;
        status.controls.lease_remaining_secs = Some(3600);
    };
    controls(&mut app);
    let free = "1 leg is at work, 2 places are free.";
    says(&mut app, &[free, "claude, for 4 h"]);
    app.snap.fleet.max_total_legs = 1;
    says(&mut app, &["1 leg is at work, no place is free."]);
    app.snap.status.as_mut().expect("status").controls.paused = true;
    says(
        &mut app,
        &["You paused the swarm. 1 leg is still at work.", "for 4 h"],
    );
    app.snap.status.as_mut().expect("status").controls.paused = false;
    // A parked leg takes no place.
    app.snap.legs[0].state = "waiting".into();
    says(
        &mut app,
        &["No leg is at work, 1 place is free.", "claude, waiting"],
    );
}

#[test]
fn without_a_leg_it_says_what_will_appear() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = view(&demo, true);
    app.snap.legs.clear();
    for size in SIZES {
        assert!(
            screen(&mut app, size).contains("The first will"),
            "{size:?}"
        );
        for code in ['i', 'p', 'j'].map(KeyCode::Char) {
            press(&mut app, code);
        }
        press(&mut app, KeyCode::Enter);
        assert!(app.composer.is_none() && app.armed.is_none());
    }
    assert_eq!(ui::focused_id(&app), None);
}

#[test]
fn finished_legs_unfold_and_a_second_click_opens_one() {
    let demo = DemoWorkspace::create().expect("demo");
    let before = events(&demo);
    for size in SIZES {
        let mut app = view(&demo, true);
        let frame = screen(&mut app, size);
        assert!(frame.contains("13 finished") && !frame.contains("+0.31"));
        press(&mut app, KeyCode::Down);
        assert_eq!(ui::focused_id(&app), None, "the fold is no record");
        press(&mut app, KeyCode::Enter);
        let frame = screen(&mut app, size);
        assert!(
            frame.contains("+0.31") && frame.contains("sealed"),
            "{size:?}"
        );
        let row = place(&app, &Intent::Select("l3".into())).expect("row of l3");
        click(&mut app, row);
        assert_eq!(ui::focused_id(&app).as_deref(), Some("l3"));
        assert!(!screen(&mut app, size).contains("Debrief"));
        click(&mut app, row);
        assert!(screen(&mut app, size).contains("Debrief"));
        let tab = place(&app, &Intent::Select("Brief".into())).expect("tab");
        click(&mut app, tab);
        assert_eq!(app.legs.section, Section::Brief);
        // Back in the list, on the same leg.
        press(&mut app, KeyCode::Esc);
        screen(&mut app, size);
        assert!(place(&app, &Intent::Select("l3".into())).is_some());
        assert_eq!(ui::focused_id(&app).as_deref(), Some("l3"));
    }
    assert_eq!(before, events(&demo), "looking never writes");
}

#[test]
fn a_leg_at_work_is_left_alone_and_an_ended_one_answers_in_private() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = view(&demo, true);
    for state in ["running", "starting"] {
        app.snap.legs[0].state = state.into();
        show(&mut app, "l4", Section::Work);
        press(&mut app, KeyCode::Char('i'));
        assert!(app.composer.is_none(), "it cannot be written to");
        assert!(screen(&mut app, SIZES[0]).contains("It answers once it has ended"));
    }

    app.snap.legs[0].state = "waiting".into();
    press(&mut app, KeyCode::Char('i'));
    assert!(app.composer.is_some(), "a parked leg may be interviewed");
    press(&mut app, KeyCode::Esc);

    show(&mut app, "l2", Section::Work);
    press(&mut app, KeyCode::Char('i'));
    let frame = screen(&mut app, SIZES[0]);
    assert!(frame.contains("No other leg reads what you say here, and it changes no result."));
    let sentinel = "DEBRIEF_PRIVATE_SENTINEL_7741";
    type_text(&mut app, sentinel);
    // What was typed belongs to this leg, and waits while the owner looks elsewhere.
    press(&mut app, KeyCode::Esc);
    assert!(screen(&mut app, SIZES[0]).contains(sentinel));
    show(&mut app, "l1", Section::Debrief);
    assert!(!screen(&mut app, SIZES[0]).contains(sentinel));
    show(&mut app, "l2", Section::Debrief);
    press(&mut app, KeyCode::Char('i'));
    assert!(app.is_composing(|p| *p == Purpose::Debrief { leg: "l2".into() }));
    press(&mut app, KeyCode::Enter);
    assert!(app.composer.is_none());

    let ledger = Ledger::open_read_only(&demo.home).expect("ledger");
    let recorded = ledger.all_events().expect("events");
    assert!(recorded.iter().any(|e| e.event_type == "debrief.recorded"));
    let feed = build_team_feed(&ledger, None, None).expect("feed");
    let feed = serde_json::to_string(&feed).expect("json");
    assert!(!feed.contains(sentinel), "a debrief never reaches the feed");
    assert!(screen(&mut app, SIZES[0]).contains(sentinel));
}

#[test]
fn outside_the_demo_a_debrief_is_refused_in_plain_words() {
    let demo = DemoWorkspace::create().expect("demo");
    let before = events(&demo);
    let mut app = view(&demo, false);
    app.open("l2");
    for size in SIZES {
        press(&mut app, KeyCode::Char('i'));
        assert!(app.composer.is_none());
        assert!(screen(&mut app, size).contains("No live debrief"));
    }
    // The stand-in conversation of the demo refuses a real home.
    app.perform(Act::Debrief {
        leg: "l2".into(),
        text: "why did this work?".into(),
    });
    assert_eq!(before, events(&demo));
}

#[test]
fn sealed_legs_show_a_family_and_nothing_else_and_break_legs_do_not_exist() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut ledger = Ledger::open(&demo.home).expect("ledger");
    // A verdict on a leg that is under embargo stays hidden.
    open_series(&mut ledger, 5);
    append(
        &mut ledger,
        "verdict.recorded",
        "bench",
        json!({
            "id": "v5", "series": "s5", "outcome": "accepted", "mean": 0.99, "se": 0.01,
            "jobs_used": 4, "jobs": ["j1"], "plan": {}, "protocol_version": 1,
            "judge_lock": sha256_hex(b"demo-judge-lock-v1"), "origin": "measured", "rung": "local",
        }),
    );
    // A series without a ruling on a question that is not closed seals its leg.
    ask(&mut ledger, 6, "build", "OPEN_SERIES_SECRET");
    start(&mut ledger, 6, json!({}));
    end(
        &mut ledger,
        6,
        json!({"answer": "decisive", "summary": "OPEN_SERIES_SECRET"}),
    );
    open_series(&mut ledger, 6);
    ask(&mut ledger, 7, "break", "BREAK_SECRET");
    start(
        &mut ledger,
        7,
        json!({"family": "gpt", "provider": "codex"}),
    );
    drop(ledger);

    let mut app = view(&demo, true);
    assert!(app.snap.leg("l7").is_none());
    for id in ["l5", "l6"] {
        let leg = app.snap.leg(id).expect(id);
        assert!(leg.sealed && leg.verdicts.is_empty());
    }
    for size in SIZES {
        for id in ["l5", "l6"] {
            for section in Section::ALL {
                for open in [true, false] {
                    app.legs.detail = None;
                    if open {
                        show(&mut app, id, section);
                    } else {
                        press(&mut app, KeyCode::Esc);
                    }
                    let frame = screen(&mut app, size);
                    for secret in [
                        "+0.99",
                        "v5",
                        "SECRET",
                        "fusion",
                        "Embargoed",
                        "speculative",
                    ] {
                        assert!(!frame.contains(secret), "{secret} of {id} at {size:?}");
                    }
                    assert!(!frame.contains("l7"));
                    if open {
                        assert!(frame.contains(SEALED), "{size:?}");
                    }
                    assert_eq!(app.legs.detail, None, "a sealed leg is never read");
                }
            }
            show(&mut app, id, Section::Work);
            for code in ['i', 'p'] {
                press(&mut app, KeyCode::Char(code));
                assert!(app.composer.is_none() && app.armed.is_none());
                assert!(app.note.as_ref().is_some_and(|n| n.text.contains(SEALED)));
            }
        }
    }
    // Asked for by name, it is not there either.
    app.open("l7");
    assert_ne!(ui::focused_id(&app).as_deref(), Some("l7"));
    assert!(load_leg_detail(&demo.home, "l7").is_err());
}

#[test]
fn a_page_shows_the_measure_the_report_the_surprise_and_leads_to_the_record() {
    let demo = DemoWorkspace::create().expect("demo");
    Ledger::open_read_only(&demo.home)
        .expect("ledger")
        .verify()
        .expect("the demo ledger is sound");
    let mut app = view(&demo, true);
    show(&mut app, "l2", Section::Work);
    let frame = screen(&mut app, SIZES[0]);
    for words in [
        "Fetch the next block early",
        "gpt, for 58 min, ended",
        "a real gain",
        "+0.68",
        "cut cache misses by 38%",
        "✦ What surprised it",
        "It beat the best that tiling",
    ] {
        assert!(frame.contains(words), "{words}\n{frame}");
    }
    press(&mut app, KeyCode::Right);
    assert!(screen(&mut app, SIZES[0]).contains("The free lane: no hint"));
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(app.copy.as_deref(), Some("l2"));
    press(&mut app, KeyCode::Enter);
    assert!(screen(&mut app, SIZES[0]).contains("give or take 0.08"));
}

#[test]
fn losses_and_doubts_do_not_look_like_gains() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = view(&demo, true);
    for (leg, words) in [
        ("l22", "−0.14"),
        ("l21", "No gain"),
        ("l27", "Could not tell"),
        ("l25", "Dropped early"),
    ] {
        show(&mut app, leg, Section::Work);
        let frame = screen(&mut app, SIZES[0]);
        assert!(frame.contains(words), "{leg}\n{frame}");
        assert!(!frame.contains("a real gain"), "{leg}");
        press(&mut app, KeyCode::Esc);
        let list = screen(&mut app, SIZES[0]);
        let words = match words {
            "−0.14" => "a loss".to_string(),
            words => words.to_lowercase(),
        };
        assert!(list.contains(&words), "{words}\n{list}");
    }
}

#[test]
fn the_choice_follows_the_leg_when_another_one_starts() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = view(&demo, true);
    app.open("l1");
    assert!(screen(&mut app, SIZES[1]).contains("Debrief"));
    press(&mut app, KeyCode::Esc);
    screen(&mut app, SIZES[1]);
    let mut ledger = Ledger::open(&demo.home).expect("ledger");
    ask(&mut ledger, 90, "build", "One more");
    start(&mut ledger, 90, json!({}));
    drop(ledger);
    app.refresh();
    assert_eq!(app.snap.legs[0].id, "l90");
    screen(&mut app, SIZES[1]);
    assert_eq!(ui::focused_id(&app).as_deref(), Some("l1"));
}

#[test]
fn the_end_of_a_long_brief_and_of_a_long_report_can_be_read() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut ledger = Ledger::open(&demo.home).expect("ledger");
    let text = "長い文章です。 Plain words that wrap where they must. ".repeat(60);
    let brief = ledger
        .store_blob(format!("# Head\n\n{text}\nLAST_LINE").as_bytes())
        .expect("blob");
    ask(&mut ledger, 80, "build", &text);
    start(&mut ledger, 80, json!({"brief": brief}));
    let result = json!({
        "answer": "partial", "summary": text, "evidence": ["v1", "not the name of a record"],
        "surprises": ["\u{1b}[2Jfirst\nsecond"], "unfinished": "The header is still copied.",
    });
    end(&mut ledger, 80, result);
    drop(ledger);
    let mut app = view(&demo, true);
    app.motion = false;
    for size in SIZES {
        show(&mut app, "l80", Section::Brief);
        screen(&mut app, size);
        press(&mut app, KeyCode::End);
        assert!(screen(&mut app, size).contains("LAST_LINE"), "{size:?}");
        press(&mut app, KeyCode::Home);
        assert!(screen(&mut app, size).contains("# Head"), "{size:?}");
        press(&mut app, KeyCode::Left);
        let mut read = screen(&mut app, size);
        let mut last = String::new();
        loop {
            press(&mut app, KeyCode::PageDown);
            let frame = screen(&mut app, size);
            if frame == last {
                break;
            }
            read.push_str(&frame);
            last = frame;
        }
        for words in [
            "It answers part of",
            "✦ What surprised it",
            "[2Jfirst",
            "second",
            "The header is still",
        ] {
            assert!(read.contains(words), "{words} at {size:?}");
        }
    }
}

#[test]
fn pinning_waits_for_enter_and_its_state_shows() {
    let demo = DemoWorkspace::create().expect("demo");
    let before = events(&demo);
    let mut app = view(&demo, true);
    show(&mut app, "l4", Section::Work);
    assert!(screen(&mut app, SIZES[0]).contains("p pin"));
    press(&mut app, KeyCode::Char('p'));
    let pin = |off| Act::Pin {
        question: "q4".into(),
        off,
    };
    assert!(app.is_armed(|a| *a == pin(false)));
    assert_eq!(before, events(&demo));
    app.tick(0.2);
    press(&mut app, KeyCode::Enter);
    assert!(screen(&mut app, SIZES[0]).contains("q4 goes first"));
    press(&mut app, KeyCode::Char('p'));
    assert!(app.is_armed(|a| *a == pin(true)));
    // Moving on lets go of it.
    press(&mut app, KeyCode::Down);
    assert!(app.armed.is_none());

    show(&mut app, "l1", Section::Work);
    assert!(!screen(&mut app, SIZES[0]).contains("p pin"));
    press(&mut app, KeyCode::Char('p'));
    assert!(app.armed.is_none(), "a closed question is not pinned");
}

#[test]
fn a_leg_that_cannot_be_read_says_so_once_and_stays_quiet() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = view(&demo, true);
    show(&mut app, "l1", Section::Work);
    let home = std::mem::replace(&mut app.home, demo.home.join("nowhere"));
    assert!(screen(&mut app, SIZES[0]).contains("This leg could not be read"));
    // Kept until the ledger is read again: no frame asks twice.
    app.home = home;
    assert!(screen(&mut app, SIZES[0]).contains("This leg could not be read"));
    app.refresh();
    assert!(screen(&mut app, SIZES[0]).contains("Tiled inner reduction"));
}

#[test]
fn thousands_of_legs_cost_no_more_than_the_ones_on_screen() {
    let demo = DemoWorkspace::create().expect("demo");
    let mut app = view(&demo, true);
    let model = app.snap.leg("l1").expect("l1").clone();
    app.snap.legs = (0..3000)
        .map(|n| hx_tui::data::Leg {
            id: format!("l{n}"),
            ..model.clone()
        })
        .collect();
    for size in SIZES {
        show(&mut app, "l0", Section::Work);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::End);
        screen(&mut app, size);
        assert!(place(&app, &Intent::Select("l2999".into())).is_some());
        let rows = app.hits().iter();
        let rows = rows.filter(|(_, i)| matches!(i, Intent::Select(id) if id.starts_with('l')));
        assert!(rows.count() <= usize::from(size.1));
        press(&mut app, KeyCode::PageUp);
        assert_ne!(ui::focused_id(&app).as_deref(), Some("l2999"));
    }
}
