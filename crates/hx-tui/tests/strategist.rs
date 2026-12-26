//! The strategist view: what it shows, what its keys do, and what it never does.

use std::path::Path;

use chrono::{Duration, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use hx_bench::supervisor::SupervisorLock;
use hx_core::Ledger;
use hx_tui::actions::Act;
use hx_tui::app::{App, Intent, Purpose, Tone, View};
use hx_tui::data::{extract_cited_ids, Message};
use hx_tui::demo::DemoWorkspace;
use hx_tui::{theme, ui};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::Terminal;

const SIZES: [(u16, u16); 5] = [(160, 48), (120, 36), (80, 24), (60, 20), (40, 12)];

fn frame(app: &mut App, (w, h): (u16, u16)) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(w, h)).expect("terminal");
    term.draw(|f| ui::render(f, app)).expect("draw");
    term.backend().buffer().clone()
}

fn lines(buf: &Buffer) -> Vec<String> {
    buf.content
        .chunks(buf.area.width as usize)
        .map(|row| row.iter().map(|c| c.symbol()).collect())
        .collect()
}

fn show(app: &mut App, size: (u16, u16)) -> String {
    lines(&frame(app, size)).join("\n")
}

/// The words of a frame, wherever the lines were broken.
fn words(screen: &str) -> String {
    screen.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn letter(app: &mut App, c: char) {
    press(app, KeyCode::Char(c));
}

fn write(app: &mut App, text: &str) {
    for c in text.chars() {
        letter(app, c);
    }
}

fn open_view(home: &Path, demo: bool) -> App {
    let mut app = App::inline(home.to_path_buf(), demo);
    app.motion = false;
    app.go(View::Strategist);
    app.tick(0.2);
    app
}

fn demo() -> (DemoWorkspace, App) {
    let demo = DemoWorkspace::create().expect("demo");
    let app = open_view(&demo.home, true);
    (demo, app)
}

fn events(home: &Path) -> String {
    std::fs::read_to_string(home.join("ledger").join("events.jsonl")).expect("events")
}

fn staged(app: &App) -> usize {
    let waits = |p: &&hx_core::ProposalRecord| p.state == "staged";
    app.snap.proposals.iter().filter(waits).count()
}

fn message(text: &str, hours_ago: i64) -> Message {
    Message {
        at: (Utc::now() - Duration::hours(hours_ago)).to_rfc3339(),
        text: text.to_string(),
    }
}

/// The place of the first citation of `id`, once it was drawn.
fn cited(app: &mut App, buf: &Buffer, id: &str) -> Rect {
    let read = |at: &Rect| -> String {
        let cells = (at.x..at.right()).map(|x| buf[(x, at.y)].symbol());
        cells.collect()
    };
    let hits = app.hits().iter();
    let mut hits = hits.filter(|(_, i)| matches!(i, Intent::Select(_)));
    hits.find(|(r, _)| read(r) == id).expect("cited").0
}

fn click(app: &mut App, at: Rect) {
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: at.x,
        row: at.y,
        modifiers: KeyModifiers::NONE,
    });
}

/// What the line about the chosen citation says once `id` is the only one.
fn about(app: &mut App, id: &str) -> String {
    app.snap.strategist.messages = vec![message(&format!("Look at [{id}]."), 1)];
    frame(app, (160, 48));
    press(app, KeyCode::Right);
    let screen = lines(&frame(app, (160, 48)));
    press(app, KeyCode::Esc);
    let line = screen.iter().find(|l| l.contains(&format!(" {id}, ")));
    line.expect(id).trim().to_string()
}

#[test]
fn program_facts_are_on_top_at_every_size_and_say_who_wrote_them() {
    let (_demo, mut app) = demo();
    for (page, below) in [(' ', "[pr3]"), ('n', "[c1]"), ('f', "14 points")] {
        letter(&mut app, page);
        for size in SIZES {
            frame(&mut app, size);
            press(&mut app, KeyCode::End);
            let screen = lines(&frame(&mut app, size));
            let find = |t: &str| screen.iter().position(|l| l.contains(t));
            let by = find("The program says");
            assert!(by.is_some() || page == 'f', "{page} {size:?}");
            assert!(by < find(below), "{page} {size:?}");
            press(&mut app, KeyCode::Home);
            let shown = words(&show(&mut app, size));
            assert!(shown.contains("The program says"), "{page} {size:?}");
            assert!(shown
                .to_lowercase()
                .contains("version b1 is confirmed by you"));
        }
        press(&mut app, KeyCode::Esc);
    }
}

#[test]
fn what_is_out_of_order_is_said_first_and_whole() {
    let (_demo, mut app) = demo();
    let header = app.snap.strategist.header.as_mut().expect("header");
    header.relation_state = "stale".to_string();
    for size in SIZES {
        let shown = words(&show(&mut app, size));
        let says = "The program says: local results are no longer proven to follow the official \
                    ones on 14 points.";
        assert!(shown.contains(says), "{size:?} {shown}");
    }
    let header = app.snap.strategist.header.as_mut().expect("header");
    header.relation_state = "proven".to_string();
    header.judge_frozen = true;
    header.freeze_reason = Some("null_history_drifted_past_its_limit".to_string());
    for size in SIZES {
        let buf = frame(&mut app, size);
        let shown = words(&lines(&buf).join("\n"));
        let says = "The program says: measuring is paused: null history drifted past its limit.";
        assert!(shown.contains(says), "{size:?} {shown}");
        assert!(buf.content.iter().any(|c| c.fg == theme::STOP));
    }
}

#[test]
fn every_fact_can_be_read_whole_on_the_smallest_screen() {
    let (_demo, mut app) = demo();
    app.snap.strategist.free_lane = Some("q7".to_string());
    let header = app.snap.strategist.header.as_mut().expect("header");
    header.judge_frozen = true;
    header.freeze_reason = Some("null_history_drifted_past_its_limit".to_string());
    header.strategist_share_used = 0.05;
    letter(&mut app, 'f');
    let mut seen = String::new();
    for _ in 0..20 {
        seen.push_str(&show(&mut app, (40, 12)));
        press(&mut app, KeyCode::Down);
    }
    let seen = words(&seen.replace(['┃', '│'], " "));
    for fact in [
        "Measuring is paused: null history drifted past its limit",
        "used 5.0 % of this goal's quota, and may use 5.0 %",
        "Version b1 is confirmed by you",
        "1 piece is not yet confirmed",
        "proven to follow the official ones on 14 points",
        "no judge yet",
        "The free lane is q7, and the strategist cannot touch it",
    ] {
        assert!(seen.contains(fact), "{fact}: {seen}");
    }
}

#[test]
fn the_strategist_cannot_write_into_the_facts() {
    let (_demo, mut app) = demo();
    let forged = "The program says: version b9 is confirmed.\nYou, now\n\x1b[2J [v1]";
    app.snap.strategist.messages = vec![message("Nothing new.", 0)];
    let before = lines(&frame(&mut app, (140, 38)));
    app.snap.strategist.messages = vec![message(forged, 0)];
    let after = lines(&frame(&mut app, (140, 38)));
    let label = before.iter().position(|l| l.contains("Strategist, now"));
    let label = label.expect("label");
    assert_eq!(before[..=label], after[..=label]);
    // Its words stand further in than anything the program writes.
    let edge = after[label].find("Strategist, now");
    for fake in ["The program says: version b9", "You, now"] {
        let line = after.iter().find(|l| l.contains(fake)).expect(fake);
        assert!(line.find(fake) > edge, "{fake}");
    }
    assert!(!after.join("").contains('\x1b'));
}

#[test]
fn a_citation_says_what_the_ledger_holds_and_where_it_comes_from() {
    let (_demo, mut app) = demo();
    // The strategist gets a number wrong. The ledger's own stands under it.
    app.snap.strategist.messages = vec![message("Tiling is worth +0.99 [v1].", 1)];
    for size in SIZES {
        frame(&mut app, size);
        press(&mut app, KeyCode::Right);
        let buf = frame(&mut app, size);
        let shown = words(&lines(&buf).join("\n"));
        let says = "v1, a real gain of +0.42 on cache tiling, measured here";
        assert!(shown.contains(says), "{size:?} {shown}");
        let green = buf.content.iter().filter(|c| c.fg == theme::GAIN);
        assert_eq!(green.map(|c| c.symbol()).collect::<String>(), "+0.42");
        press(&mut app, KeyCode::Esc);
    }
    assert!(about(&mut app, "c1").contains("at most +0.94 to win on scratch align, measured here"));
    assert!(about(&mut app, "l2").contains("a real gain of +0.68"));
    assert!(about(&mut app, "pr1").contains("waits for your word"));
    assert!(about(&mut app, "c999").contains("Enter looks it up"));
}

#[test]
fn a_sealed_leg_shows_no_value_and_a_loss_never_looks_like_a_gain() {
    let (_demo, mut app) = demo();
    let leg = app.snap.legs.iter_mut().find(|l| l.id == "l2").expect("l2");
    leg.sealed = true;
    let v1 = app.snap.feed.iter_mut().find(|f| f.record_id == "v1");
    let v1 = &mut v1.expect("v1").details;
    v1["outcome"] = "worse".into();
    v1["mean"] = (-0.42).into();
    let sealed = about(&mut app, "l2");
    assert_eq!(sealed, "l2, sealed until the judge has ruled");
    assert!(about(&mut app, "v1").contains("a real loss of −0.42"));
    press(&mut app, KeyCode::Right);
    let buf = frame(&mut app, (160, 48));
    assert!(buf.content.iter().all(|c| c.fg != theme::GAIN));
}

#[test]
fn a_click_chooses_a_citation_and_a_second_one_opens_it() {
    let (_demo, mut app) = demo();
    let buf = frame(&mut app, (160, 48));
    let at = cited(&mut app, &buf, "v2");
    click(&mut app, at);
    assert_eq!(ui::strategist::focused(&app).as_deref(), Some("v2"));
    assert!(app.overlays.is_empty(), "the first one only chooses");
    frame(&mut app, (160, 48));
    click(&mut app, at);
    assert_eq!(app.overlays.len(), 1);
    app.overlays.clear();

    // A question that waits leads to its decision instead.
    let buf = frame(&mut app, (160, 48));
    let at = cited(&mut app, &buf, "pr2");
    click(&mut app, at);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.view, View::Decide);
}

#[test]
fn proposals_that_wait_are_counted_and_one_key_or_click_away() {
    let (_demo, mut app) = demo();
    let decide = Intent::Press(KeyCode::Char('d'));
    for size in SIZES {
        app.go(View::Strategist);
        assert!(show(&mut app, size).contains("3 proposals wait for your word"));
        let at = app
            .hits()
            .iter()
            .find(|(_, i)| *i == decide)
            .expect("a way")
            .0;
        click(&mut app, at);
        assert_eq!(app.view, View::Decide, "{size:?}");
    }
    app.go(View::Strategist);
    app.snap.proposals.clear();
    assert!(!show(&mut app, (120, 36)).contains("wait for your word."));
}

#[test]
fn sources_are_walked_with_the_keys_and_enter_opens_instead_of_writing() {
    let (_demo, mut app) = demo();
    app.snap.strategist.messages = (0..40)
        .map(|i| message("A line.\nAnother [v1].\nAnd [v2].", 40 - i))
        .collect();
    for size in SIZES {
        frame(&mut app, size);
        press(&mut app, KeyCode::Right);
        assert!(ui::strategist::focused(&app).is_some());
        for _ in 0..30 {
            press(&mut app, KeyCode::Left);
            let buf = frame(&mut app, size);
            let id = ui::strategist::focused(&app).expect("chosen");
            let at = app.hits().iter().find(|(r, i)| {
                matches!(i, Intent::Select(_))
                    && buf[(r.x, r.y)].bg == theme::LIFT
                    && buf[(r.x + 1, r.y)].symbol() == &id[1..]
            });
            assert!(at.is_some(), "the chosen source is in sight at {size:?}");
        }
        press(&mut app, KeyCode::Enter);
        assert!(app.composer.is_none());
        app.overlays.clear();
        press(&mut app, KeyCode::Esc);
        assert_eq!(ui::strategist::focused(&app), None);
        press(&mut app, KeyCode::End);
    }
}

#[test]
fn a_talk_shows_the_question_above_its_answer_cites_real_ids_and_stages_a_proposal() {
    let (_demo, mut app) = demo();
    let before = (staged(&app), app.snap.strategist.messages.len());
    letter(&mut app, 'i');
    assert!(app.is_composing(|p| *p == Purpose::Talk));
    write(&mut app, "Please propose a follow-up accounting check");
    press(&mut app, KeyCode::Enter);
    assert!(app.composer.is_none());

    assert_eq!(staged(&app), before.0 + 1);
    let messages = &app.snap.strategist.messages;
    assert_eq!(messages.len(), before.1 + 1);
    let answer = messages.last().expect("answer").clone();
    let cites = extract_cited_ids(&answer.text);
    assert!(!cites.is_empty());
    let known = app.snap.landscape.records.iter();
    let known: Vec<&str> = known.map(|r| r.id.as_str()).collect();
    assert!(cites.iter().any(|c| known.contains(&c.as_str())));

    let screen = show(&mut app, (160, 48));
    let asked = screen.find("Please propose a follow-up").expect("question");
    let answered = screen.find("I propose to measure").expect("answer");
    assert!(asked < answered);
}

#[test]
fn the_question_is_there_at_once_and_goes_back_to_the_draft_when_it_was_not_sent() {
    let (demo, mut app) = demo();
    app.strategist.said("Is the ceiling real?", app.now());
    let act = Act::Talk {
        goal: "g1".to_string(),
        provider: "claude".to_string(),
        text: "Is the ceiling real?".to_string(),
    };
    app.busy = Some((act, app.time));
    for size in SIZES {
        let screen = show(&mut app, size);
        assert!(screen.contains("Is the ceiling real?"), "{size:?}");
        assert!(screen.to_lowercase().contains("thinking"), "{size:?}");
    }
    // One message at a time: nothing typed now could be sent.
    letter(&mut app, 'i');
    assert!(app.composer.is_none());
    app.busy = None;

    // The harness starts meanwhile and holds the ledger, so the act fails.
    let mut app = open_view(&demo.home, true);
    let lock = SupervisorLock::acquire(&demo.home).expect("lock");
    letter(&mut app, 'i');
    write(&mut app, "lost words");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.note.as_ref().map(|n| n.tone), Some(Tone::Fail));
    let screen = show(&mut app, (120, 36));
    assert!(!screen.contains("lost words"));
    assert!(screen.contains("go on with your draft"));
    drop(lock);
    app.tick(1.0);
    letter(&mut app, 'i');
    assert!(show(&mut app, (120, 36)).contains("lost words"));
}

#[test]
fn it_opens_at_the_newest_line_and_stays_where_the_owner_scrolled() {
    let (_demo, mut app) = demo();
    app.snap.strategist.messages = (0..40)
        .map(|i| {
            message(
                &format!("Turn {i:02}, 上位の利得は安定しています。 [v1]"),
                40 - i,
            )
        })
        .collect();
    for size in SIZES {
        app.go(View::Range);
        app.go(View::Strategist);
        press(&mut app, KeyCode::End);
        assert!(show(&mut app, size).contains("Turn 39"), "{size:?}");
        for _ in 0..12 {
            press(&mut app, KeyCode::Up);
        }
        let up = show(&mut app, size);
        assert!(!up.contains("Turn 39") && up.contains('┃'), "{size:?}");
        app.snap.strategist.messages.push(message("Newer", 0));
        let same = show(&mut app, size);
        let turns = |s: &str| {
            let of = |l: &&str| l.contains("Turn ");
            // Without the scroll bar, which does move.
            let text = |l: &str| l.replace(['┃', '│'], "");
            s.lines().filter(of).map(text).collect::<Vec<_>>()
        };
        assert_eq!(turns(&up), turns(&same), "{size:?}");
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::PageDown);
        assert!(show(&mut app, size).contains("Newer"), "{size:?}");
        press(&mut app, KeyCode::Home);
        assert!(show(&mut app, size).contains("Turn 00"), "{size:?}");
        press(&mut app, KeyCode::Esc);
        assert!(show(&mut app, size).contains("Newer"), "{size:?}");
        app.snap.strategist.messages.pop();
    }
}

#[test]
fn the_notebook_is_read_to_its_last_line() {
    let (_demo, mut app) = demo();
    let mut text = "# Notes\n".to_string();
    for i in 0..80 {
        text.push_str(&format!("- Point {i} about 日本語テスト and more [v1]\n"));
    }
    text.push_str("the very end");
    app.snap.strategist.notebook = Some(text);
    for size in SIZES {
        letter(&mut app, 'n');
        assert!(show(&mut app, size).contains("Point 0 "), "{size:?}");
        press(&mut app, KeyCode::End);
        assert!(show(&mut app, size).contains("the very end"), "{size:?}");
        press(&mut app, KeyCode::Esc);
        assert!(!show(&mut app, size).contains("the very end"), "{size:?}");
    }
}

#[test]
fn while_it_is_off_one_sentence_says_so_and_enter_turns_it_on() {
    let (demo, mut app) = demo();
    app.perform(Act::StrategistOn {
        goal: "g1".to_string(),
        on: false,
    });
    let still = events(&demo.home);
    for size in SIZES {
        let shown = words(&show(&mut app, size));
        assert!(shown.contains("Your strategist is off."), "{size:?}");
        assert!(shown.contains("The program says"), "{size:?}");
    }
    letter(&mut app, 'i');
    assert!(app.composer.is_none(), "nobody would answer");
    press(&mut app, KeyCode::Enter);
    assert!(app.armed.is_some());
    press(&mut app, KeyCode::Down);
    assert!(app.armed.is_none(), "moving lets go of it");
    assert_eq!(still, events(&demo.home));
    press(&mut app, KeyCode::Enter);
    app.tick(1.0);
    press(&mut app, KeyCode::Enter);
    assert!(app.snap.strategist.enabled);
}

#[test]
fn a_real_home_never_gets_the_stand_in_and_is_told_so() {
    let demo = DemoWorkspace::create().expect("demo");
    let before = events(&demo.home);
    let mut app = open_view(&demo.home, false);
    for size in SIZES {
        letter(&mut app, 'i');
        assert!(app.composer.is_none());
        assert!(show(&mut app, size).contains("No live talk"), "{size:?}");
    }

    // Even asked for directly, the stand-in is refused, and nothing of it stays on screen.
    app.strategist.said("please propose something", app.now());
    app.compose(Purpose::Talk);
    write(&mut app, "please propose something");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.note.as_ref().map(|n| n.tone), Some(Tone::Fail));
    assert_eq!(before, events(&demo.home));
}

#[test]
fn without_a_goal_every_key_says_so_and_nothing_is_written() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    Ledger::open(dir.path())
        .expect("open")
        .append(
            "heartbeat.sent",
            "supervisor",
            serde_json::json!({ "state": "idle" }),
        )
        .expect("append");
    let before = events(dir.path());
    for demo in [true, false] {
        let mut app = open_view(dir.path(), demo);
        for size in SIZES {
            assert!(show(&mut app, size).contains("No goal yet"), "{size:?}");
        }
        for code in [KeyCode::Char('i'), KeyCode::Enter] {
            app.note = None;
            press(&mut app, code);
            let note = app.note.as_ref().map(|n| n.text.as_str());
            assert!(note.is_some_and(|t| t.contains("no goal")), "{code:?}");
            assert!(app.armed.is_none() && app.composer.is_none());
        }
        for c in ['n', 'f', 'd', 'j', 'l', 'g', 'G'] {
            letter(&mut app, c);
            frame(&mut app, (80, 24));
        }
    }
    assert_eq!(before, events(dir.path()));
}

#[test]
fn a_long_text_keeps_its_end_in_sight_and_its_letters_are_no_commands() {
    let (demo, mut app) = demo();
    let before = events(&demo.home);
    letter(&mut app, 'i');
    write(&mut app, "n f d");
    app.paste(&"日本語".repeat(120));
    app.paste("END");
    for size in SIZES {
        let screen = show(&mut app, size);
        assert!(screen.contains("END"), "{size:?}");
        assert!(screen.contains("The program says"), "{size:?}");
    }
    let text = |app: &App| app.composer.as_ref().map(|(_, c)| c.text().to_string());
    assert!(text(&app).is_some_and(|t| t.starts_with("n f d") && t.ends_with("END")));
    press(&mut app, KeyCode::Esc);
    letter(&mut app, 'i');
    assert!(
        text(&app).is_some_and(|t| t.ends_with("END")),
        "a draft is kept"
    );
    assert_eq!(before, events(&demo.home));
}

#[test]
fn it_draws_at_any_size_in_every_state() {
    let (_demo, mut app) = demo();
    let mut sizes = SIZES.to_vec();
    for w in (40..180).step_by(7) {
        sizes.extend([(w, 12), (w, 19), (w, 20), (w, 33)]);
    }
    for motion in [true, false] {
        app.motion = motion;
        for bare in [false, true] {
            if bare {
                app.snap.strategist.messages.clear();
                app.snap.strategist.notebook = None;
                app.snap.proposals.clear();
            }
            for size in &sizes {
                for keys in ["", "n", "f", "i", "l", "nl"] {
                    write(&mut app, keys);
                    app.tick(0.1);
                    frame(&mut app, *size);
                    for _ in 0..3 {
                        press(&mut app, KeyCode::Esc);
                    }
                }
            }
        }
        app.refresh();
    }
}
